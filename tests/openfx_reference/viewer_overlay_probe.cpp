// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "ofxImageEffect.h"
#include "ofxDrawSuite.h"
#include "ofxInteract.h"
#include "ofxKeySyms.h"
#include "ofxMessage.h"
#include "ofxParam.h"
#include "ofxParametricParam.h"
#include <cmath>
#include <cstddef>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <limits>
#include <optional>
#include <string>
#include <string_view>
#ifdef MONDRIAN_PARAMETRIC_BACKGROUND_PROBE
#ifdef _WIN32
#include <windows.h>
#include <GL/gl.h>
#elif defined(__APPLE__)
#define GL_SILENCE_DEPRECATION
#include <OpenGL/gl.h>
#else
#include <GL/gl.h>
#endif
#endif

namespace {
const OfxPropertySuiteV1* property = nullptr;
const OfxImageEffectSuiteV1* image = nullptr;
const OfxParameterSuiteV1* param = nullptr;
const OfxParametricParameterSuiteV1* parametric = nullptr;
const OfxInteractSuiteV1* interact = nullptr;
const OfxDrawSuiteV1* paint = nullptr;
const OfxMessageSuiteV2* messages = nullptr;
OfxHost* host = nullptr;
OfxImageEffectHandle effect = nullptr;
OfxImageMemoryHandle overlayMemory = nullptr;
constexpr size_t overlayMemoryBytes = 257;
OfxParamHandle amount = nullptr;
OfxParamSetHandle editableParams = nullptr;
OfxParamHandle position = nullptr;
OfxParamHandle spatialPattern = nullptr;
OfxParamHandle radius = nullptr;
OfxParamHandle shape = nullptr;
OfxParamHandle tint = nullptr;
OfxParamHandle offset = nullptr;
OfxParamHandle color = nullptr;
OfxParamHandle shift = nullptr;
OfxParamHandle direction = nullptr;
OfxParamHandle transfer = nullptr;
double transferPressX = 0.0;
OfxParamHandle variant = nullptr;
OfxParamHandle privateState = nullptr;
OfxParamHandle privateText = nullptr;
OfxParamHandle privateResource = nullptr;
OfxPropertySetHandle privateParams = nullptr;
bool privatePending = false;
constexpr const char* privateInitial = "committed";
constexpr const char* privateSynced = "opaque-\xCE\xB2\nline 2";
const char* privateMode() { return std::getenv("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC"); }
bool parametricMode() { return std::getenv("MONDRIAN_OPENFX_VIEWER_PARAMETRIC") != nullptr; }
bool commandPrivateMode(const char* mode) { return mode && std::strncmp(mode, "command", 7) == 0; }
bool numericPrivateMode(const char* mode) {
  return mode && (std::strcmp(mode, "command-numeric") == 0 ||
      std::strcmp(mode, "command-numeric-invalid") == 0 || std::strcmp(mode, "command-ui-numeric") == 0);
}
bool textPrivateMode(const char* mode) {
  return mode && (std::strcmp(mode, "command-ui-text") == 0 ||
      std::strcmp(mode, "command-ui-text-unbound") == 0 ||
      std::strcmp(mode, "command-ui-text-equivalent") == 0);
}
constexpr const char* textSynced = "staged-\xCE\xB2\nsecond line";
constexpr const char* relativeResource = "sync-resource.dat";
constexpr double numericInitial = 0.25;
constexpr double numericSynced = 0.6250000000000001;
constexpr const char* variantDraft = "variant.\xCE\xB2";
constexpr const char* variantSettled = "variant.final";
OfxDrawContextHandle lastDraw = nullptr;
bool overlayLive = false;
bool overlayFocused = false;
bool desktopShiftHeld = false;
bool overlayEditing = false;
bool overlayMoved = false;
bool reentrantRadiusEdit = false;
OfxPointD renderedScale{};
std::optional<double> renderedTime;
std::optional<int> renderedRadius;
std::optional<int> notifiedRadius;
double renderedAmount = 0;

bool log(const char* name) {
  const char* path = std::getenv("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG");
  if (!path) return false;
  std::ofstream file(std::filesystem::u8path(path), std::ios::app);
  file << name << '\n';
  file.flush();
  return file.good();
}

OfxStatus exerciseParameterIdleMemory(const char* receipt) {
  if (!std::getenv("MONDRIAN_OPENFX_TEST_PARAMETER_IDLE_MEMORY")) return kOfxStatOK;
  OfxImageMemoryHandle allocation = nullptr;
  const auto status = image->imageMemoryAlloc(effect, overlayMemoryBytes, &allocation);
  if (status != kOfxStatOK) {
    if (status == kOfxStatErrMemory && !log("parameter-idle-memory-refused")) return kOfxStatFailed;
    return status;
  }
  void* pixels = nullptr;
  bool touched = false;
  if (image->imageMemoryLock(allocation, &pixels) == kOfxStatOK && pixels) {
    std::memset(pixels, 0x5a, overlayMemoryBytes);
    touched = image->imageMemoryUnlock(allocation) == kOfxStatOK;
  }
  const auto released = image->imageMemoryFree(allocation);
  return touched && released == kOfxStatOK && log(receipt) ? kOfxStatOK : kOfxStatFailed;
}

#ifdef MONDRIAN_PARAMETRIC_BACKGROUND_PROBE
OfxStatus transferBackground(const char* action, const void* raw, OfxPropertySetHandle in,
                             OfxPropertySetHandle) {
  if (std::strcmp(action, kOfxActionDescribe) == 0) return kOfxStatOK;
  if (std::strcmp(action, kOfxActionCreateInstance) == 0)
    return glGetString(GL_VERSION) && log("background-create") ? kOfxStatOK : kOfxStatFailed;
  if (std::strcmp(action, kOfxActionDestroyInstance) == 0)
    return glGetString(GL_VERSION) && effect && log("background-destroy") ? kOfxStatOK : kOfxStatFailed;
  if (std::strcmp(action, kOfxInteractActionDraw) != 0) return kOfxStatFailed;
  const auto handle = static_cast<OfxInteractHandle>(const_cast<void*>(raw));
  OfxPropertySetHandle props = nullptr;
  void* associated = nullptr;
  double time = 0, value = 0;
  if (interact->interactGetPropertySet(handle, &props) != kOfxStatOK ||
      property->propGetPointer(props, kOfxPropEffectInstance, 0, &associated) != kOfxStatOK ||
      associated != effect || property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      renderedTime != time ||
      parametric->parametricParamGetValue(transfer, 0, time, 1.0, &value) != kOfxStatOK ||
      parametric->parametricParamSetNthControlPoint(transfer, 0, time, 1, 1.0, 0.25, false)
          != kOfxStatErrUnsupported) return kOfxStatFailed;
  const auto memory = exerciseParameterIdleMemory("parametric-idle-memory");
  if (memory != kOfxStatOK) return memory;
  if (!log("background-draw")) return kOfxStatFailed;
  glColor4ub(static_cast<GLubyte>(value * 128), 0, 192, 255);
  const bool inspector = std::getenv("MONDRIAN_OPENFX_VIEWER_BACKGROUND_INSPECTOR") != nullptr;
  glBegin(GL_QUADS);
  glVertex2d(inspector ? 0.0 : -2.0, inspector ? 0.5 : 3.0);
  glVertex2d(inspector ? 0.5 : 2.0, inspector ? 0.5 : 3.0);
  glVertex2d(inspector ? 0.5 : 2.0, inspector ? 1.0 : 7.0);
  glVertex2d(inspector ? 0.0 : -2.0, inspector ? 1.0 : 7.0);
  glEnd();
  return glGetError() == GL_NO_ERROR ? kOfxStatOK : kOfxStatFailed;
}
#endif

OfxStatus legacy(const char*, const void*, OfxPropertySetHandle, OfxPropertySetHandle) {
  log("wrong-v1");
  return kOfxStatFailed;
}

OfxStatus editTransfer(OfxInteractHandle handle, OfxTime time, double penX, bool down, bool motion) {
  const double first = std::nextafter(0.375, 1.0);
  const double prior = down ? 1.0 : motion ? first : 0.5;
  if (down) transferPressX = penX;
  const bool noOp = motion && penX == transferPressX;
  const double next = down || noOp ? first : motion ? 0.5 : 0.625;
  double x = 0, y = 0;
  if (parametric->parametricParamGetNthControlPoint(transfer, 0, time, 1, &x, &y) != kOfxStatOK ||
      x != 1.0 || y != prior ||
      (down && param->paramEditBegin(editableParams, "Edit transfer curve") != kOfxStatOK) ||
      (noOp &&
       (parametric->parametricParamSetNthControlPoint(transfer, 0, time, 1, x, 0.125, false) != kOfxStatOK ||
        parametric->parametricParamGetValue(transfer, 0, time, 1.0, &y) != kOfxStatOK || y != 0.125)) ||
      parametric->parametricParamSetNthControlPoint(transfer, 0, time, 1, x, next, false) != kOfxStatOK ||
      parametric->parametricParamGetValue(transfer, 0, time, 1.0, &y) != kOfxStatOK || y != next ||
      (!down && !motion && param->paramEditEnd(editableParams) != kOfxStatOK) ||
      !log(down ? "curve-down" : noOp ? "curve-noop" : motion ? "curve-motion" : "curve-up") ||
      interact->interactRedraw(handle) != kOfxStatOK) return kOfxStatFailed;
  return motion ? kOfxStatReplyDefault : kOfxStatOK;
}

OfxStatus overlay(const char* action, const void* raw, OfxPropertySetHandle in, OfxPropertySetHandle) {
  const bool retryMemory = std::getenv("MONDRIAN_OPENFX_VIEWER_RETRY_MEMORY") != nullptr;
  if (std::strcmp(action, kOfxActionDescribe) == 0) {
    if (retryMemory) {
      static const void* refusedDescriptor = nullptr;
      if (!refusedDescriptor && effect && log("overlay-describe-memory")) {
        refusedDescriptor = raw;
        return kOfxStatErrMemory;
      }
      if (refusedDescriptor != raw) return kOfxStatErrBadHandle;
    }
    return effect && log("overlay-describe") ? kOfxStatOK : kOfxStatFailed;
  }
  auto handle = static_cast<OfxInteractHandle>(const_cast<void*>(raw));
  OfxPropertySetHandle props = nullptr;
  void* associated = nullptr;
  if (!effect || interact->interactGetPropertySet(handle, &props) != kOfxStatOK ||
      property->propGetPointer(props, kOfxPropEffectInstance, 0, &associated) != kOfxStatOK ||
      associated != effect) return kOfxStatFailed;

  if (std::strcmp(action, kOfxActionCreateInstance) == 0) {
    if (retryMemory) {
      static OfxInteractHandle refusedInstance = nullptr;
      static bool retried = false;
      if (!refusedInstance && !retried && log("overlay-create-memory")) {
        refusedInstance = handle;
        return kOfxStatErrMemory;
      }
      if (!retried) {
        if (refusedInstance != handle) return kOfxStatErrBadHandle;
        refusedInstance = nullptr;
        retried = true;
      }
    }
    if (overlayLive || !log("overlay-create")) return kOfxStatFailed;
    overlayLive = true;
    return interact->interactRedraw(handle);
  }
  if (std::strcmp(action, kOfxActionDestroyInstance) == 0) {
    if (!overlayLive || overlayFocused || paint->setLineWidth(lastDraw, 2) != kOfxStatFailed ||
        param->paramSetValue(amount, 999.0) != kOfxStatErrUnsupported ||
        !log("overlay-destroy") ||
        messages->clearPersistentMessage(effect) != kOfxStatOK ||
        messages->message(effect, kOfxMessageLog, "overlay.close", "%s", "overlay retired") !=
            kOfxStatOK) return kOfxStatFailed;
    if (overlayMemory) {
      void* pixels = nullptr;
      if (image->imageMemoryLock(overlayMemory, &pixels) != kOfxStatOK || !pixels ||
          static_cast<unsigned char*>(pixels)[overlayMemoryBytes - 1] != 0x5a ||
          image->imageMemoryUnlock(overlayMemory) != kOfxStatOK ||
          image->imageMemoryFree(overlayMemory) != kOfxStatOK ||
          !log("overlay-memory-release")) return kOfxStatFailed;
      overlayMemory = nullptr;
    }
    overlayLive = false;
    return kOfxStatOK;
  }
  if (std::strcmp(action, kOfxInteractActionGainFocus) == 0) {
    if (!overlayLive || overlayFocused || !log("focus-gain")) return kOfxStatFailed;
    overlayFocused = true;
    return kOfxStatReplyDefault;
  }
  if (std::strcmp(action, kOfxInteractActionLoseFocus) == 0) {
    if (!overlayFocused || !log("focus-loss")) return kOfxStatFailed;
    overlayFocused = false;
    desktopShiftHeld = false;
    overlayEditing = false;
    return kOfxStatOK;
  }
  const bool keyDown = std::strcmp(action, kOfxInteractActionKeyDown) == 0;
  const bool keyRepeat = std::strcmp(action, kOfxInteractActionKeyRepeat) == 0;
  const bool keyUp = std::strcmp(action, kOfxInteractActionKeyUp) == 0;
  if (keyDown || keyRepeat || keyUp) {
    const bool desktopKeys = std::getenv("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS") != nullptr;
    int symbol = -1;
    char* text = nullptr;
    double time = -1;
    double scale[2]{};
    if (!overlayFocused || !in ||
        property->propGetInt(in, kOfxPropKeySym, 0, &symbol) != kOfxStatOK ||
        property->propGetString(in, kOfxPropKeyString, 0, &text) != kOfxStatOK || !text ||
        property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK || renderedTime != time ||
        property->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
        scale[0] != renderedScale.x || scale[1] != renderedScale.y) return kOfxStatFailed;
    if (desktopKeys && symbol == kOfxKey_space && std::strcmp(text, " ") == 0)
      return log(keyUp ? "key-declined-up" : "key-declined") ? kOfxStatReplyDefault : kOfxStatFailed;
    if (desktopKeys && symbol == kOfxKey_Shift_L && text[0] == '\0') {
      if (keyRepeat || desktopShiftHeld != keyUp) return kOfxStatFailed;
      if (std::getenv("MONDRIAN_OPENFX_VIEWER_MIXED_INPUT") && overlayEditing) {
        if (param->paramSetValue(amount, 999.0) != kOfxStatErrUnsupported ||
            param->paramEditEnd(editableParams) != kOfxStatErrMissingHostFeature)
          return kOfxStatFailed;
      }
      desktopShiftHeld = keyDown;
      return log(keyDown ? "shift-down" : "shift-up") ? kOfxStatReplyDefault : kOfxStatFailed;
    }
    if (symbol != ((desktopKeys || keyDown) ? kOfxKey_Unknown : kOfxKey_Return) ||
        std::strcmp(text, (desktopKeys || keyDown) ? "\xce\xb2" : "") != 0 ||
        !log(keyDown ? "key-down" : keyRepeat ? "key-repeat" : "key-up")) return kOfxStatFailed;
    if (desktopKeys && desktopShiftHeld == keyUp) return kOfxStatFailed;
    const bool groupedKeys = desktopKeys && std::getenv("MONDRIAN_OPENFX_VIEWER_GROUPED_KEYS");
    if (groupedKeys && keyUp) return param->paramEditEnd(editableParams);
    if (keyUp) return kOfxStatOK;
    const auto value = keyDown ? 0.625 : (desktopKeys ? 0.75 : 0.375);
    if (groupedKeys) {
      if (keyDown && param->paramEditBegin(editableParams, "Adjust by key") != kOfxStatOK)
        return kOfxStatFailed;
      return param->paramSetValue(amount, value);
    }
    if (param->paramEditBegin(editableParams, "Adjust by key") != kOfxStatOK ||
        param->paramSetValue(amount, value) != kOfxStatOK ||
        param->paramEditEnd(editableParams) != kOfxStatOK) return kOfxStatFailed;
    return keyDown || desktopKeys ? kOfxStatOK : kOfxStatReplyDefault;
  }
  const bool down = std::strcmp(action, kOfxInteractActionPenDown) == 0;
  const bool motion = std::strcmp(action, kOfxInteractActionPenMotion) == 0;
  const bool up = std::strcmp(action, kOfxInteractActionPenUp) == 0;
  if (down || motion || up) {
    double point[2]{}, pressure = -1, time = -1;
    int viewport[2]{}, pattern = 0;
    if (!overlayFocused || !in ||
        param->paramGetValue(spatialPattern, &pattern) != kOfxStatOK ||
        property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        renderedTime != time ||
        property->propGetDoubleN(in, kOfxInteractPropPenPosition, 2, point) != kOfxStatOK ||
        property->propGetIntN(in, kOfxInteractPropPenViewportPosition, 2, viewport) != kOfxStatOK ||
        property->propGetDouble(in, kOfxInteractPropPenPressure, 0, &pressure) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    if (transfer) return editTransfer(handle, time, point[0], down, motion);
    if (std::getenv("MONDRIAN_OPENFX_VIEWER_MIXED_INPUT")) {
      if (down) {
        if (overlayEditing || !desktopShiftHeld ||
            param->paramEditBegin(editableParams, "Constrain Viewer drag") != kOfxStatOK)
          return kOfxStatFailed;
        overlayEditing = true;
      }
      if (!overlayEditing || (up && desktopShiftHeld)) return kOfxStatFailed;
      const auto value = down ? 0.375 : up ? 0.75 : desktopShiftHeld ? 0.5 : 0.625;
      if (param->paramSetValue(amount, value) != kOfxStatOK) return kOfxStatFailed;
      if (up) {
        if (param->paramEditEnd(editableParams) != kOfxStatOK) return kOfxStatFailed;
        overlayEditing = false;
      }
      return log(down ? "mixed-down" : up ? "mixed-up" : desktopShiftHeld ? "mixed-constrained" : "mixed-free")
          ? kOfxStatOK : kOfxStatFailed;
    }
    if (down) {
      overlayMoved = false;
      reentrantRadiusEdit = false;
      if (param->paramEditBegin(editableParams, nullptr) != kOfxStatErrValue) return kOfxStatFailed;
      const auto group = param->paramEditBegin(editableParams, "Move Viewer Position");
      const auto status = param->paramSetValue(amount, 0.375);
      overlayEditing = status == kOfxStatOK;
      if (overlayEditing) {
        if (group != kOfxStatOK ||
            param->paramEditBegin(editableParams, "Nested edit") != kOfxStatErrExists) return kOfxStatFailed;
      } else if (status != kOfxStatErrUnsupported || group != kOfxStatErrMissingHostFeature) {
        return kOfxStatFailed;
      }
      if (param->paramSetValue(position, 11.25, -2.5) != status ||
          param->paramSetValue(radius, -7) != status ||
          param->paramSetValue(tint, 0.125, 0.25, 0.375, 0.625) != status ||
          param->paramSetValue(offset, -3, 4, 5) != status ||
          param->paramSetValue(color, 0.125, 0.625, 0.25) != status ||
          param->paramSetValue(shift, -2, 7) != status ||
          param->paramSetValue(direction, 1.125, -2.25, 3.5) != status ||
          param->paramSetValue(variant, variantDraft) != status) return kOfxStatFailed;
      if (overlayEditing) {
        if (!reentrantRadiusEdit) return kOfxStatFailed;
        char* stagedKey = nullptr;
        if (param->paramSetValue(variant, "Draft label") != kOfxStatErrValue ||
            param->paramSetValueAtTime(variant, time, variantSettled) != kOfxStatErrUnsupported ||
            param->paramGetValueAtTime(variant, time, &stagedKey) != kOfxStatOK ||
            !stagedKey || std::strcmp(stagedKey, variantDraft) != 0) return kOfxStatFailed;
        int stagedRadius = 0, stagedShape = 0, position[3]{};
        double rgba[4]{};
        if (param->paramGetValueAtTime(tint, time, &rgba[0], &rgba[1], &rgba[2], &rgba[3]) != kOfxStatOK ||
            rgba[0] != 0.125 || rgba[1] != 0.25 || rgba[2] != 0.375 || rgba[3] != 0.625 ||
            param->paramSetValueAtTime(offset, time, 1, 2, 3) != kOfxStatErrUnsupported ||
            param->paramGetValue(offset, &position[0], &position[1], &position[2]) != kOfxStatOK ||
            position[0] != -3 || position[1] != 4 || position[2] != 5) return kOfxStatFailed;
        if (param->paramSetValue(radius, 100) != kOfxStatErrValue ||
            param->paramSetValue(shape, 2) != kOfxStatErrValue ||
            param->paramSetValueAtTime(radius, time, 3) != kOfxStatErrUnsupported ||
            param->paramSetValueAtTime(shape, time, 0) != kOfxStatErrUnsupported ||
            param->paramGetValueAtTime(radius, time, &stagedRadius) != kOfxStatOK ||
            param->paramGetValue(shape, &stagedShape) != kOfxStatOK ||
            stagedRadius != -7 || stagedShape != 1) return kOfxStatFailed;
      }
    }
    if (overlayEditing) {
      double value = 0;
      if (param->paramGetValue(amount, &value) != kOfxStatOK || value != (overlayMoved ? 0.5 : 0.375) ||
          param->paramSetValueAtTime(amount, time, 0.75) != kOfxStatErrUnsupported) {
        return kOfxStatFailed;
      }
      double x = 0, y = 0;
      if (param->paramSetValue(position, 999.0, std::numeric_limits<double>::infinity()) !=
              kOfxStatErrValue ||
          param->paramGetValueAtTime(position, time, &x, &y) != kOfxStatOK ||
          x != (overlayMoved ? 14.5 : 11.25) || y != (overlayMoved ? -3.25 : -2.5) ||
          param->paramSetValueAtTime(position, time, 37.25, -8.5) != kOfxStatErrUnsupported) {
        return kOfxStatFailed;
      }
      if (motion) {
        if (param->paramSetValue(amount, 0.5) != kOfxStatOK ||
            param->paramSetValue(position, 14.5, -3.25) != kOfxStatOK) return kOfxStatFailed;
        overlayMoved = true;
      }
      if (up) {
        if (param->paramSetValue(amount, 0.625) != kOfxStatOK ||
            param->paramSetValue(spatialPattern, 0) != kOfxStatOK ||
            param->paramSetValue(radius, 9) != kOfxStatOK ||
            param->paramSetValue(shape, 1) != kOfxStatOK ||
            param->paramSetValue(tint, 0.25, 0.375, 0.625, 0.75) != kOfxStatOK ||
            param->paramSetValue(offset, -7, 8, 9) != kOfxStatOK ||
            param->paramSetValue(color, 0.75, 0.375, 0.5) != kOfxStatOK ||
            param->paramSetValue(shift, 9, -5) != kOfxStatOK ||
            param->paramSetValue(direction, -3.75, 2.125, 1.5) != kOfxStatOK ||
            param->paramSetValue(variant, variantSettled) != kOfxStatOK ||
            param->paramSetValue(position, 37.25, -8.5) != kOfxStatOK) return kOfxStatFailed;
        // The raw worker gate uses nonzero release pressure to probe a
        // plugin which exits the interaction without ending its edit.
        if (pressure == 0.125) return kOfxStatOK;
        if (param->paramEditEnd(editableParams) != kOfxStatOK ||
            param->paramEditEnd(editableParams) != kOfxStatErrValue ||
            param->paramEditBegin(editableParams, "Finalize Viewer Position") != kOfxStatOK ||
            param->paramEditEnd(editableParams) != kOfxStatOK) return kOfxStatFailed;
        privatePending = privateState != nullptr;
      }
    } else if (!down && param->paramSetValue(amount, 0.5) != kOfxStatErrUnsupported) {
      return kOfxStatFailed;
    }
    if (pattern) {
      // The authored asymmetric 64x64 test claims the right half only.
      if (point[0] <= 0 || point[0] >= 64 || point[1] <= 0 || point[1] >= 64 ||
          pressure != (up ? 0.0 : 1.0)) return kOfxStatFailed;
      if (down && point[0] < 32) return kOfxStatReplyDefault;
    } else if (point[0] != 1.25 || point[1] != -2.5 || viewport[0] != 1 || viewport[1] != 3 ||
               pressure != (down ? 0.75 : motion ? 0.5 : 0.0)) {
      return kOfxStatFailed;
    }
    if (!log(down ? "pen-down" : motion ? "pen-motion" : "pen-up")) return kOfxStatFailed;
    if (motion) return kOfxStatReplyDefault;
    return interact->interactRedraw(handle);
  }
  if (std::strcmp(action, kOfxInteractActionDraw) != 0) return kOfxStatReplyDefault;

  void* context = nullptr;
  double time = 0, scale = 0, value = 0;
  if (!overlayLive || !in || !log("overlay-draw") ||
      property->propGetPointer(in, kOfxInteractPropDrawContext, 0, &context) != kOfxStatOK || !context ||
      property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      !renderedTime || time != *renderedTime ||
      property->propGetDouble(in, kOfxInteractPropPixelScale, 0, &scale) != kOfxStatOK ||
      param->paramGetValue(amount, &value) != kOfxStatOK ||
      param->paramSetValue(amount, 999.0) != kOfxStatErrUnsupported ||
      param->paramSetValue(position, 999.0, 999.0) != kOfxStatErrUnsupported ||
      param->paramSetValue(radius, 9) != kOfxStatErrUnsupported ||
      param->paramSetValue(shape, 1) != kOfxStatErrUnsupported ||
      param->paramSetValue(tint, 0.125, 0.25, 0.375, 0.625) != kOfxStatErrUnsupported ||
      param->paramEditBegin(editableParams, "Draw edit") != kOfxStatErrMissingHostFeature) return kOfxStatFailed;
  if (std::getenv("MONDRIAN_OPENFX_VIEWER_IDLE_MEMORY") && !overlayMemory) {
    void* pixels = nullptr;
    const auto status = image->imageMemoryAlloc(effect, overlayMemoryBytes, &overlayMemory);
    if (status != kOfxStatOK) { return status; }
    if (image->imageMemoryLock(overlayMemory, &pixels) != kOfxStatOK || !pixels) return kOfxStatFailed;
    std::memset(pixels, 0x5a, overlayMemoryBytes);
    if (image->imageMemoryUnlock(overlayMemory) != kOfxStatOK ||
        !log("overlay-memory-admitted")) return kOfxStatFailed;
  }
  const bool drafting = value != renderedAmount;
  double x = 0, y = 0;
  if (drafting && (!overlayEditing || value != (overlayMoved ? 0.5 : 0.375) ||
      param->paramGetValue(position, &x, &y) != kOfxStatOK ||
      x != (overlayMoved ? 14.5 : 11.25) || y != (overlayMoved ? -3.25 : -2.5))) {
    return kOfxStatFailed;
  }
  if (lastDraw && paint->setLineWidth(lastDraw, 9) != kOfxStatFailed) {
    log("stale-draw-accepted");
    return kOfxStatFailed;
  }
  lastDraw = static_cast<OfxDrawContextHandle>(context);
  if (messages->message(effect, kOfxMessageLog, "overlay.draw", "%s", "overlay drew") != kOfxStatOK ||
      (scale == 2.0 &&
       messages->setPersistentMessage(effect, kOfxMessageWarning, "overlay.warning", "%s",
           "overlay warning") != kOfxStatOK)) return kOfxStatFailed;
  OfxRGBAColourF theme{};
  if (paint->getColour(lastDraw, kOfxStandardColourOverlaySelected, &theme) != kOfxStatOK ||
      paint->setColour(lastDraw, &theme) != kOfxStatOK ||
      paint->setLineWidth(lastDraw, 0) != kOfxStatOK ||
      paint->setLineStipple(lastDraw, kOfxDrawLineStipplePatternDotDash) != kOfxStatOK) return kOfxStatFailed;
  const OfxPointD points[] = {{scale, time}, {scale + 2, time + 1}, {scale, time + 2}};
  if (paint->draw(lastDraw, kOfxDrawPrimitiveRectangle, points, 3) != kOfxStatErrValue) {
    return kOfxStatFailed;
  }
  for (const auto primitive : {kOfxDrawPrimitiveLines, kOfxDrawPrimitiveLineStrip,
       kOfxDrawPrimitiveLineLoop, kOfxDrawPrimitiveRectangle, kOfxDrawPrimitivePolygon,
       kOfxDrawPrimitiveEllipse}) {
    const auto status = paint->draw(lastDraw, primitive, points,
        primitive == kOfxDrawPrimitivePolygon ? 3 : 2);
    // Deliberately ignore a sink failure to check host-side batch rejection.
    if (status == kOfxStatFailed) return kOfxStatOK;
    if (status != kOfxStatOK) return status;
    if (scale == 19.0) return kOfxStatFailed;
  }
  if (paint->drawText(lastDraw, "\xc2", points, kOfxDrawTextAlignmentLeft) != kOfxStatErrValue) {
    log("non-utf8-draw-accepted");
    return kOfxStatFailed;
  }
  if (drafting) {
    const OfxPointD point{x, y};
    if (paint->drawText(lastDraw, "draft", &point, kOfxDrawTextAlignmentLeft) != kOfxStatOK) {
      return kOfxStatFailed;
    }
  }
  const auto textStatus = paint->drawText(lastDraw, "\xce\xb1", points,
      kOfxDrawTextAlignmentCenterH | kOfxDrawTextAlignmentBaseline);
  return textStatus == kOfxStatFailed ? kOfxStatOK : textStatus;
}

void setHost(OfxHost* offered) { host = offered; }

template<class T>
const T* fetch(const char* name) { return static_cast<const T*>(host->fetchSuite(host->host, name, 1)); }

OfxStatus render(OfxImageEffectHandle handle, OfxPropertySetHandle in) {
  double time = 0, scale[2]{};
  int window[4]{};
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle target = nullptr;
  int pattern = 0, radiusValue = 0, shapeOrdinal = 0;
  double level = 0, rgba[4]{};
  int displacement[3]{}, shiftValue[2]{};
  double rgb[3]{}, vector[3]{};
  char* key = nullptr;
  if (handle != effect || property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      param->paramGetValueAtTime(spatialPattern, time, &pattern) != kOfxStatOK ||
      param->paramGetValueAtTime(amount, time, &level) != kOfxStatOK ||
      param->paramGetValueAtTime(radius, time, &radiusValue) != kOfxStatOK ||
      param->paramGetValueAtTime(shape, time, &shapeOrdinal) != kOfxStatOK ||
      param->paramGetValueAtTime(tint, time, &rgba[0], &rgba[1], &rgba[2], &rgba[3]) != kOfxStatOK ||
      param->paramGetValueAtTime(offset, time, &displacement[0], &displacement[1], &displacement[2]) != kOfxStatOK ||
      param->paramGetValueAtTime(color, time, &rgb[0], &rgb[1], &rgb[2]) != kOfxStatOK ||
      param->paramGetValueAtTime(shift, time, &shiftValue[0], &shiftValue[1]) != kOfxStatOK ||
      param->paramGetValueAtTime(direction, time, &vector[0], &vector[1], &vector[2]) != kOfxStatOK ||
      param->paramGetValueAtTime(variant, time, &key) != kOfxStatOK || !key ||
      property->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
      property->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
      image->clipGetHandle(handle, kOfxImageEffectOutputClipName, &clip, nullptr) != kOfxStatOK ||
      image->clipGetImage(clip, time, nullptr, &target) != kOfxStatOK) return kOfxStatFailed;
  bool privateRestored = false;
  if (privateState) {
    // The suite's thread-local string borrow is valid until the next string query.
    const std::string selected(key);
    char* value = nullptr;
    if (param->paramGetValue(privateState, &value) != kOfxStatOK || !value ||
        (std::strcmp(value, privateInitial) != 0 && std::strcmp(value, privateSynced) != 0)) {
      image->clipReleaseImage(target);
      return kOfxStatFailed;
    }
    privateRestored = std::strcmp(value, privateSynced) == 0;
    if (privateParams) {
      int dirty = -1;
      if (property->propGetInt(privateParams, kOfxPropParamSetNeedsSyncing, 0, &dirty) != kOfxStatOK ||
          dirty != ((std::strcmp(privateMode(), "dirty") == 0 || commandPrivateMode(privateMode())) && !privateRestored ? 1 : 0)) {
        image->clipReleaseImage(target);
        return kOfxStatFailed;
      }
    }
    // Variant is used below, after the property suite replaced its string.
    if (param->paramGetValue(variant, &key) != kOfxStatOK || !key || selected != key) {
      image->clipReleaseImage(target);
      return kOfxStatFailed;
    }
  }
  if (privateText) {
    char* text = nullptr;
    char* path = nullptr;
    const bool readText = param->paramGetValue(privateText, &text) == kOfxStatOK && text;
    const bool initial = readText && text[0] == '\0';
    const bool restored = readText && std::strcmp(text, textSynced) == 0;
    const bool readPath = param->paramGetValue(privateResource, &path) == kOfxStatOK && path;
    const std::string_view resource = readPath ? path : "";
    const bool absolute = (readPath && (path[0] == '/' || path[0] == '\\')) ||
        (resource.size() > 2 && resource[1] == ':');
    if ((!initial || !readPath || !resource.empty()) &&
        (!restored || !absolute || !log("private-resource-ready"))) {
      image->clipReleaseImage(target);
      return kOfxStatFailed;
    }
  }
  if (privateParams && numericPrivateMode(privateMode())) {
    int dirty = -1;
    if (property->propGetInt(privateParams, kOfxPropParamSetNeedsSyncing, 0, &dirty) != kOfxStatOK ||
        dirty != (level == numericInitial ? 1 : 0)) {
      image->clipReleaseImage(target);
      return kOfxStatFailed;
    }
  }
  int bounds[4]{}, rowBytes = 0;
  void* data = nullptr;
  auto status = kOfxStatFailed;
  double transferValue = 0.0;
  if (transfer &&
      parametric->parametricParamGetValue(transfer, 0, time, 1.0, &transferValue) != kOfxStatOK) {
    image->clipReleaseImage(target);
    return kOfxStatFailed;
  }
  const bool compoundDraft = std::strcmp(key, variantDraft) == 0 && rgba[0] == 0.125 && rgba[1] == 0.25 &&
      rgba[2] == 0.375 && rgba[3] == 0.625 &&
      displacement[0] == -3 && displacement[1] == 4 && displacement[2] == 5 &&
      rgb[0] == 0.125 && rgb[1] == 0.625 && rgb[2] == 0.25 &&
      shiftValue[0] == -2 && shiftValue[1] == 7 &&
      vector[0] == 1.125 && vector[1] == -2.25 && vector[2] == 3.5;
  const bool compoundSettled = std::strcmp(key, variantSettled) == 0 && rgb[0] == 0.75 && rgb[1] == 0.375 && rgb[2] == 0.5 &&
      shiftValue[0] == 9 && shiftValue[1] == -5 &&
      vector[0] == -3.75 && vector[1] == 2.125 && vector[2] == 1.5;
  if (property->propGetIntN(target, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      property->propGetInt(target, kOfxImagePropRowBytes, 0, &rowBytes) == kOfxStatOK &&
      property->propGetPointer(target, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      window[0] >= bounds[0] && window[1] >= bounds[1] &&
      window[2] <= bounds[2] && window[3] <= bounds[3]) {
    for (int y = window[1]; y < window[3]; ++y) {
      auto* row = reinterpret_cast<float*>(static_cast<char*>(data) +
          static_cast<std::ptrdiff_t>(y - bounds[1]) * rowBytes);
      for (int x = window[0]; x < window[2]; ++x) {
        auto* pixel = row + 4 * (x - bounds[0]);
        const bool right = x >= bounds[0] + (bounds[2] - bounds[0]) / 2;
        const bool top = y >= bounds[1] + (bounds[3] - bounds[1]) / 2;
        pixel[0] = pattern && right ? 0.375f : 0.125f;
        if (compoundDraft || compoundSettled) pixel[0] += 0.125f;
        pixel[1] = pattern && top ? 0.0625f : static_cast<float>(level);
        if (transfer) pixel[1] = static_cast<float>(transferValue);
        pixel[2] = privateRestored && std::strcmp(privateMode(), "app") != 0
            ? 0.875f : radiusValue == -7 && shapeOrdinal == 1 ? 0.75f : 0.5f;
        pixel[3] = 1.0f;
      }
    }
    status = kOfxStatOK;
  }
  if (image->clipReleaseImage(target) != kOfxStatOK) return kOfxStatFailed;
  if (status == kOfxStatOK) {
    // Restoring the gesture is an independent author change. The plugin
    // must receive UserEdited even though the preceding publication did not.
    if (renderedTime == time && renderedScale.x == scale[0] && renderedScale.y == scale[1] &&
        renderedRadius == -7 && radiusValue == 0 && notifiedRadius != radiusValue) {
      log("radius-restore-missing-user-edit");
      return kOfxStatFailed;
    }
    renderedRadius = radiusValue;
    notifiedRadius.reset();
    renderedTime = time;
    renderedScale = {scale[0], scale[1]};
    renderedAmount = level;
  }
  return status;
}

OfxStatus entry(const char* action, const void* raw, OfxPropertySetHandle in, OfxPropertySetHandle) {
  if (std::strcmp(action, kOfxActionLoad) == 0) {
    property = fetch<OfxPropertySuiteV1>(kOfxPropertySuite);
    image = fetch<OfxImageEffectSuiteV1>(kOfxImageEffectSuite);
    param = fetch<OfxParameterSuiteV1>(kOfxParameterSuite);
    parametric = parametricMode() ? fetch<OfxParametricParameterSuiteV1>(kOfxParametricParameterSuite) : nullptr;
    interact = fetch<OfxInteractSuiteV1>(kOfxInteractSuite);
    paint = fetch<OfxDrawSuiteV1>(kOfxDrawSuite);
    messages = static_cast<const OfxMessageSuiteV2*>(
        host->fetchSuite(host->host, kOfxMessageSuite, 2));
    int overlays = 0, custom = 0, major = 0, minor = 0;
    return property && image && param && messages && (!parametricMode() || parametric) &&
        !host->fetchSuite(host->host, kOfxDrawSuite, 2) &&
        property->propGetInt(host->host, kOfxImageEffectPropSupportsOverlays, 0, &overlays) == kOfxStatOK &&
        property->propGetInt(host->host, kOfxPropAPIVersion, 0, &major) == kOfxStatOK && major == 1 &&
        property->propGetInt(host->host, kOfxPropAPIVersion, 1, &minor) == kOfxStatOK &&
        ((overlays == 1 && minor == 5 && interact && paint) ||
          (overlays == 0 && minor == 4 && !interact && !paint)) &&
        property->propGetInt(host->host, kOfxParamHostPropSupportsCustomInteract, 0, &custom) == kOfxStatOK &&
        custom == 0 ? kOfxStatOK : kOfxStatErrMissingHostFeature;
  }
  const auto handle = static_cast<OfxImageEffectHandle>(const_cast<void*>(raw));
  if (std::strcmp(action, kOfxActionDescribe) == 0) {
    OfxPropertySetHandle props = nullptr;
    return image->getPropertySet(handle, &props) == kOfxStatOK &&
        property->propSetString(props, kOfxPropLabel, 0,
            paint ? "Viewer Overlay V2" : "Viewer Overlay Legacy") == kOfxStatOK &&
        property->propSetString(props, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextGenerator) == kOfxStatOK &&
        property->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat) == kOfxStatOK &&
        property->propSetPointer(props, kOfxImageEffectPluginPropOverlayInteractV1, 0, reinterpret_cast<void*>(&legacy)) == kOfxStatOK &&
        property->propSetPointer(props, kOfxImageEffectPluginPropOverlayInteractV2, 0, reinterpret_cast<void*>(&overlay)) == kOfxStatOK
        ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxImageEffectActionDescribeInContext) == 0) {
    OfxPropertySetHandle props = nullptr, value = nullptr;
    OfxParamSetHandle parameters = nullptr;
    if (image->getParamSet(handle, &parameters) != kOfxStatOK) return kOfxStatFailed;
    if (parametric &&
        (param->paramDefine(parameters, kOfxParamTypeParametric, "Transfer", &value) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropAnimates, 0, 1) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropParametricDimension, 0, 2) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropPersistant, 0, 1) != kOfxStatOK)) return kOfxStatFailed;
#ifdef MONDRIAN_PARAMETRIC_BACKGROUND_PROBE
    if (parametric && property->propSetPointer(value, kOfxParamPropParametricInteractBackground,
        0, reinterpret_cast<void*>(&transferBackground)) != kOfxStatOK) return kOfxStatFailed;
#endif
    if (textPrivateMode(privateMode()) &&
        (param->paramDefine(parameters, kOfxParamTypeString, "Private Text", &value) != kOfxStatOK ||
         property->propSetString(value, kOfxParamPropStringMode, 0, kOfxParamStringIsMultiLine) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropSecret, 0, 1) != kOfxStatOK ||
         param->paramDefine(parameters, kOfxParamTypeString, "Private Resource", &value) != kOfxStatOK ||
         property->propSetString(value, kOfxParamPropStringMode, 0, kOfxParamStringIsFilePath) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropStringFilePathExists, 0, 1) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropSecret, 0, 1) != kOfxStatOK)) return kOfxStatFailed;
    if (privateMode() && !numericPrivateMode(privateMode()) && !textPrivateMode(privateMode()) &&
        (param->paramDefine(parameters, kOfxParamTypeCustom, "Private State", &value) != kOfxStatOK ||
         property->propSetInt(value, kOfxParamPropSecret, 0, 1) != kOfxStatOK ||
         property->propSetString(value, kOfxPropLabel, 0, "Private State") != kOfxStatOK ||
         property->propSetString(value, kOfxParamPropDefault, 0, privateInitial) != kOfxStatOK)) {
      return kOfxStatFailed;
    }
    return image->clipDefine(handle, kOfxImageEffectOutputClipName, &props) == kOfxStatOK &&
        property->propSetString(props, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeDouble, "Amount", &value) == kOfxStatOK &&
        property->propSetDouble(value, kOfxParamPropDefault, 0, numericInitial) == kOfxStatOK &&
        (!numericPrivateMode(privateMode()) ||
         (property->propSetInt(value, kOfxParamPropSecret, 0, 1) == kOfxStatOK &&
          property->propSetInt(value, kOfxParamPropEnabled, 0, 0) == kOfxStatOK)) &&
        param->paramDefine(parameters, kOfxParamTypeBoolean, "SpatialPattern", &value) == kOfxStatOK &&
        property->propSetString(value, kOfxPropLabel, 0, "Spatial Pattern") == kOfxStatOK &&
        property->propSetInt(value, kOfxParamPropDefault, 0, 0) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeDouble2D, "Position", &value) == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropDoubleType, 0, kOfxParamDoubleTypeXYAbsolute) == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropDefaultCoordinateSystem, 0, kOfxParamCoordinatesNormalised) == kOfxStatOK &&
        property->propSetDouble(value, kOfxParamPropDefault, 0, 0.25) == kOfxStatOK &&
        property->propSetDouble(value, kOfxParamPropDefault, 1, 0.75) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeInteger, "Radius", &value) == kOfxStatOK &&
        property->propSetInt(value, kOfxParamPropDefault, 0, 0) == kOfxStatOK &&
        property->propSetInt(value, kOfxParamPropMin, 0, -10) == kOfxStatOK &&
        property->propSetInt(value, kOfxParamPropMax, 0, 10) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeChoice, "Shape", &value) == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceOption, 0, "Round") == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceOption, 1, "Square") == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeRGBA, "Tint", &value) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeInteger3D, "Offset", &value) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeRGB, "Color", &value) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeInteger2D, "Shift", &value) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeDouble3D, "Direction", &value) == kOfxStatOK &&
        param->paramDefine(parameters, kOfxParamTypeStrChoice, "Variant", &value) == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceOption, 0, "Final label") == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceOption, 1, "Default label") == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceOption, 2, "Draft label") == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceEnum, 0, variantSettled) == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceEnum, 1, "variant.initial") == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropChoiceEnum, 2, variantDraft) == kOfxStatOK &&
        property->propSetString(value, kOfxParamPropDefault, 0, "variant.initial") == kOfxStatOK
        ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxActionCreateInstance) == 0) {
    OfxParamSetHandle parameters = nullptr;
    if (effect || image->getParamSet(handle, &parameters) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Amount", &amount, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Position", &position, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Radius", &radius, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Shape", &shape, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Tint", &tint, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Offset", &offset, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Color", &color, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Shift", &shift, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Direction", &direction, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "Variant", &variant, nullptr) != kOfxStatOK ||
        param->paramGetHandle(parameters, "SpatialPattern", &spatialPattern, nullptr) != kOfxStatOK ||
        (parametric && param->paramGetHandle(parameters, "Transfer", &transfer, nullptr) != kOfxStatOK) ||
        !log("effect-create")) return kOfxStatFailed;
    privateState = nullptr;
    privateText = nullptr;
    privateResource = nullptr;
    privatePending = false;
    privateParams = nullptr;
    if (const char* mode = privateMode()) {
      const bool numeric = numericPrivateMode(mode);
      const bool text = textPrivateMode(mode);
      if (text &&
          (param->paramGetHandle(parameters, "Private Text", &privateText, nullptr) != kOfxStatOK ||
           param->paramGetHandle(parameters, "Private Resource", &privateResource, nullptr) != kOfxStatOK)) {
        return kOfxStatFailed;
      }
      if (!numeric && !text &&
          param->paramGetHandle(parameters, "Private State", &privateState, nullptr) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      OfxPropertySetHandle set = nullptr;
      int dimension = -1;
      if (param->paramSetGetPropertySet(parameters, &set) != kOfxStatOK ||
          property->propGetDimension(set, kOfxPropParamSetNeedsSyncing, &dimension) != kOfxStatOK ||
          dimension != 0) return kOfxStatFailed;
      const bool command = commandPrivateMode(mode);
      if (numeric) {
        double restored = 0;
        if (param->paramGetValue(amount, &restored) != kOfxStatOK) return kOfxStatFailed;
        privatePending = restored == numericInitial;
      } else if (text) {
        char* restored = nullptr;
        if (param->paramGetValue(privateText, &restored) != kOfxStatOK || !restored) return kOfxStatFailed;
        privatePending = restored[0] == '\0' ||
            std::strcmp(mode, "command-ui-text-equivalent") == 0;
      } else if (command) {
        char* restored = nullptr;
        if (param->paramGetValue(privateState, &restored) != kOfxStatOK || !restored) {
          return kOfxStatFailed;
        }
        privatePending = std::strcmp(restored, privateInitial) == 0;
      }
      if (std::strcmp(mode, "clean") == 0 || std::strcmp(mode, "dirty") == 0 || command) {
        if (property->propSetInt(set, kOfxPropParamSetNeedsSyncing, 1, 1) != kOfxStatErrBadIndex ||
            property->propSetInt(set, kOfxPropParamSetNeedsSyncing, 0,
                                (std::strcmp(mode, "dirty") == 0 || privatePending) ? 1 : 0) != kOfxStatOK) {
          return kOfxStatFailed;
        }
        privateParams = set;
      }
    }
    effect = handle;
    editableParams = parameters;
    renderedTime.reset();
    renderedRadius.reset();
    notifiedRadius.reset();
    return kOfxStatOK;
  }
  if (std::strcmp(action, kOfxActionSyncPrivateData) == 0 && privateText) {
    if (!privatePending || in || !log("private-sync")) return kOfxStatFailed;
    privatePending = false;
    char* proposed = nullptr;
    return param->paramSetValue(privateText, textSynced) == kOfxStatOK &&
        param->paramGetValue(privateText, &proposed) == kOfxStatOK && proposed &&
        std::strcmp(proposed, textSynced) == 0 &&
        param->paramSetValue(privateResource, relativeResource) == kOfxStatOK
        ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxActionSyncPrivateData) == 0 && numericPrivateMode(privateMode())) {
    if (!privatePending || in || !log("private-sync")) return kOfxStatFailed;
    privatePending = false;
    double value = 0;
    if (param->paramSetValue(amount, numericSynced) != kOfxStatOK ||
        param->paramGetValue(amount, &value) != kOfxStatOK || value != numericSynced) return kOfxStatFailed;
    if (std::strcmp(privateMode(), "command-numeric-invalid") == 0) {
      // Returning OK must not publish the other writes after a rejected setter.
      return param->paramSetValue(radius, 11) == kOfxStatErrValue ? kOfxStatOK : kOfxStatFailed;
    }
    int pattern = 0;
    return param->paramSetValue(radius, -6) == kOfxStatOK &&
        param->paramSetValue(shape, 1) == kOfxStatOK &&
        param->paramSetValue(offset, -3, 4, 5) == kOfxStatOK &&
        param->paramSetValue(variant, variantSettled) == kOfxStatOK &&
        param->paramGetValue(spatialPattern, &pattern) == kOfxStatOK &&
        param->paramSetValue(spatialPattern, !pattern) == kOfxStatOK &&
        param->paramSetValue(spatialPattern, pattern) == kOfxStatOK
        ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxActionSyncPrivateData) == 0 && privateState) {
    if (!privatePending || in || !log("private-sync")) return kOfxStatFailed;
    const auto memory = exerciseParameterIdleMemory("private-idle-memory");
    if (memory != kOfxStatOK) return memory;
    privatePending = false;
    const char* finalValue = std::strcmp(privateMode(), "equal") == 0 ? privateInitial : privateSynced;
    char* staged = nullptr;
    if (param->paramSetValue(privateState, "discarded intermediate state") != kOfxStatOK ||
        param->paramSetValue(privateState, finalValue) != kOfxStatOK ||
        param->paramGetValue(privateState, &staged) != kOfxStatOK || !staged ||
        std::strcmp(staged, finalValue) != 0) return kOfxStatFailed;
    return std::strcmp(privateMode(), "fail") == 0 || std::strcmp(privateMode(), "command-fail") == 0 ||
        std::strcmp(privateMode(), "command-ui-fail") == 0 ? kOfxStatFailed : kOfxStatOK;
  }
  if (std::strcmp(action, kOfxImageEffectActionRender) == 0) return render(handle, in);
  if (std::strcmp(action, kOfxActionInstanceChanged) == 0 &&
      (overlayLive || renderedRadius == -7)) {
    char* reason = nullptr;
    char* name = nullptr;
    if (property->propGetString(in, kOfxPropChangeReason, 0, &reason) != kOfxStatOK ||
        property->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK ||
        !reason || !name) return kOfxStatFailed;
    if (std::strcmp(name, "Radius") == 0 &&
        std::strcmp(reason, kOfxChangeUserEdited) == 0) {
      int value = 0;
      if (param->paramGetValue(radius, &value) != kOfxStatOK) return kOfxStatFailed;
      notifiedRadius = value;
      if (overlayLive && overlayEditing && value == -7) {
        // A real plugin can react to a UserEdited notice by writing another parameter.
        // Replay of our already-notified edit must not take this branch.
        log("radius-user-edited-minus7");
        return param->paramSetValue(shape, 0);
      }
    }
    if (overlayEditing && std::strcmp(reason, kOfxChangePluginEdited) == 0 &&
        std::strcmp(name, "Radius") == 0) {
      double time = 0, scale[2]{};
      int value = 0;
      if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
          renderedTime != time ||
          property->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
          scale[0] != renderedScale.x || scale[1] != renderedScale.y ||
          param->paramGetValueAtTime(radius, time, &value) != kOfxStatOK) return kOfxStatFailed;
      if (value == -7) {
        const auto status = param->paramSetValue(shape, 1);
        reentrantRadiusEdit = status == kOfxStatOK;
        return status;
      }
    }
  }
  if (std::strcmp(action, kOfxActionDestroyInstance) == 0) {
    if (overlayLive || effect != handle || !log("effect-destroy")) return kOfxStatFailed;
    effect = nullptr;
    transfer = nullptr;
    return kOfxStatOK;
  }
  return kOfxStatReplyDefault;
}

OfxPlugin plugin{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.viewer-overlay", 1, 0, setHost, entry};
}

extern "C" {
OfxExport int OfxGetNumberOfPlugins() { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
}
