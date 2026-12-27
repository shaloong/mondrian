// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "ofxDrawSuite.h"
#include "ofxImageEffect.h"
#include "ofxInteract.h"
#include "ofxParam.h"
#include "ofxPixels.h"
#include "ofxProperty.h"
#include <algorithm>
#include <cstddef>
#include <cstring>
#include <memory>
#include <limits>
#include <vector>

namespace {
OfxHost* host = nullptr;

void setHost(OfxHost* value) { host = value; }

struct InstanceFacts {
  unsigned char startup = 0;
  unsigned changes = 0;
  unsigned pluginChanges = 0;
};

OfxStatus bytesOverlay(const char* action, const void* raw,
                       OfxPropertySetHandle in, OfxPropertySetHandle) {
  if (!std::strcmp(action, kOfxActionDescribe) ||
      !std::strcmp(action, kOfxActionCreateInstance) ||
      !std::strcmp(action, kOfxActionDestroyInstance)) return kOfxStatOK;
  const auto* properties = static_cast<const OfxPropertySuiteV1*>(
      host->fetchSuite(host->host, kOfxPropertySuite, 1));
  if (!properties) return kOfxStatErrMissingHostFeature;
  if (!std::strcmp(action, kOfxInteractActionDraw)) {
    const auto* paint = static_cast<const OfxDrawSuiteV1*>(
        host->fetchSuite(host->host, kOfxDrawSuite, 1));
    void* draw = nullptr;
    const OfxPointD line[] = {{1.5, 2.5}, {13.5, 12.5}};
    const OfxRGBAColourF color{1.f, .5f, .25f, 1.f};
    if (!paint || properties->propGetPointer(in, kOfxInteractPropDrawContext, 0, &draw) != kOfxStatOK ||
        !draw) return kOfxStatFailed;
    const auto canvas = static_cast<OfxDrawContextHandle>(draw);
    if (paint->setColour(canvas, &color) != kOfxStatOK) return kOfxStatFailed;
    return paint->draw(canvas, kOfxDrawPrimitiveLines, line, 2);
  }
  const bool down = !std::strcmp(action, kOfxInteractActionPenDown);
  const bool motion = !std::strcmp(action, kOfxInteractActionPenMotion);
  const bool up = !std::strcmp(action, kOfxInteractActionPenUp);
  if (!down && !motion && !up) return kOfxStatReplyDefault;
  const auto* image = static_cast<const OfxImageEffectSuiteV1*>(
      host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
  const auto* parameters = static_cast<const OfxParameterSuiteV1*>(
      host->fetchSuite(host->host, kOfxParameterSuite, 1));
  const auto* interact = static_cast<const OfxInteractSuiteV1*>(
      host->fetchSuite(host->host, kOfxInteractSuite, 1));
  if (!image || !parameters || !interact) return kOfxStatErrMissingHostFeature;
  auto handle = static_cast<OfxInteractHandle>(const_cast<void*>(raw));
  OfxPropertySetHandle props = nullptr;
  OfxParamSetHandle set = nullptr;
  OfxPropertySetHandle setProps = nullptr;
  OfxParamHandle payload = nullptr, empty = nullptr;
  void* effect = nullptr;
  OfxTime time = 0;
  if (interact->interactGetPropertySet(handle, &props) != kOfxStatOK ||
      properties->propGetPointer(props, kOfxPropEffectInstance, 0, &effect) != kOfxStatOK ||
      properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      image->getParamSet(static_cast<OfxImageEffectHandle>(effect), &set) != kOfxStatOK ||
      parameters->paramSetGetPropertySet(set, &setProps) != kOfxStatOK ||
      parameters->paramGetHandle(set, "payload", &payload, nullptr) != kOfxStatOK ||
      parameters->paramGetHandle(set, "empty", &empty, nullptr) != kOfxStatOK)
    return kOfxStatFailed;
  // Viewer writeback must leave unrelated dirty private state pending.
  if (down) {
    if (properties->propSetInt(setProps, kOfxPropParamSetNeedsSyncing, 0, 1) != kOfxStatOK)
      return kOfxStatFailed;
  } else {
    int dirty = 0;
    if (properties->propGetInt(setProps, kOfxPropParamSetNeedsSyncing, 0, &dirty) != kOfxStatOK || dirty != 1)
      return kOfxStatFailed;
  }
  const OfxTime later = time + 2.0;
  const unsigned char marker = 1;
  const OfxBytes on{&marker, 1}, off{};
  OfxBytes current{};
  if (parameters->paramGetValueAtTime(payload, time, &current) != kOfxStatOK ||
      (motion ? (current.length != 1 || current.data[0] != marker) : current.length != 0))
    return kOfxStatFailed;
  if (down && (parameters->paramEditBegin(set, "Paint Bytes keys") != kOfxStatOK ||
      // Explicit key equal to the held value before this action.
      parameters->paramSetValueAtTime(payload, later, &off) != kOfxStatOK))
    return kOfxStatFailed;
  if (parameters->paramSetValueAtTime(payload, time, motion ? &off : &on) != kOfxStatOK ||
      parameters->paramGetValueAtTime(payload, time, &current) != kOfxStatOK ||
      (motion ? current.length != 0 : (current.length != 1 || current.data[0] != marker)))
    return kOfxStatFailed;
  if (up && (parameters->paramSetValueAtTime(payload, later, &on) != kOfxStatOK ||
      parameters->paramSetValue(empty, &on) != kOfxStatOK ||
      parameters->paramEditEnd(set) != kOfxStatOK))
    return kOfxStatFailed;
  return motion ? kOfxStatReplyDefault : kOfxStatOK;
}

template<unsigned Seed, bool Animated = false>
OfxStatus run(const char* action, const void* handle, OfxPropertySetHandle inArgs, OfxPropertySetHandle) {
  try {
    if (!std::strcmp(action, kOfxActionLoad) || !std::strcmp(action, kOfxActionUnload))
      return kOfxStatOK;
    const auto* image = static_cast<const OfxImageEffectSuiteV1*>(
        host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
    const auto* properties = static_cast<const OfxPropertySuiteV1*>(
        host->fetchSuite(host->host, kOfxPropertySuite, 1));
    const auto* parameters = static_cast<const OfxParameterSuiteV1*>(
        host->fetchSuite(host->host, kOfxParameterSuite, 1));
    if (!image || !properties || !parameters) return kOfxStatErrMissingHostFeature;
    auto descriptor = reinterpret_cast<OfxImageEffectHandle>(const_cast<void*>(handle));
    if (!std::strcmp(action, kOfxActionDescribe)) {
      OfxPropertySetHandle props = nullptr;
      if (image->getPropertySet(descriptor, &props) != kOfxStatOK ||
          properties->propSetString(props, kOfxPropLabel, 0, "Bytes Default Probe") != kOfxStatOK ||
          properties->propSetString(props, kOfxImageEffectPropSupportedContexts, 0,
                                    kOfxImageEffectContextFilter) != kOfxStatOK ||
          properties->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0,
                                    kOfxBitDepthFloat) != kOfxStatOK ||
          (Animated && properties->propSetPointer(props, kOfxImageEffectPluginPropOverlayInteractV2, 0,
              reinterpret_cast<void*>(&bytesOverlay)) != kOfxStatOK))
        return kOfxStatFailed;
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxImageEffectActionDescribeInContext)) {
      for (const char* name : {kOfxImageEffectOutputClipName, kOfxImageEffectSimpleSourceClipName}) {
        OfxPropertySetHandle props = nullptr;
        if (image->clipDefine(descriptor, name, &props) != kOfxStatOK ||
            properties->propSetString(props, kOfxImageEffectPropSupportedComponents, 0,
                                      kOfxImageComponentRGBA) != kOfxStatOK)
          return kOfxStatFailed;
      }
      OfxParamSetHandle params = nullptr;
      OfxPropertySetHandle payload = nullptr, empty = nullptr, trigger = nullptr, disabled = nullptr;
      if (image->getParamSet(descriptor, &params) != kOfxStatOK ||
          parameters->paramDefine(params, kOfxParamTypeBytes, "payload", &payload) != kOfxStatOK ||
          parameters->paramDefine(params, kOfxParamTypeBytes, "empty", &empty) != kOfxStatOK ||
          properties->propSetInt(payload, kOfxParamPropPersistant, 0, 1) != kOfxStatOK ||
          properties->propSetInt(payload, kOfxParamPropAnimates, 0, Animated) != kOfxStatOK ||
          properties->propSetInt(empty, kOfxParamPropPersistant, 0, 1) != kOfxStatOK ||
          parameters->paramDefine(params, kOfxParamTypePushButton, "apply-opaque", &trigger) != kOfxStatOK ||
          parameters->paramDefine(params, kOfxParamTypePushButton, "disabled", &disabled) != kOfxStatOK ||
          properties->propSetInt(disabled, kOfxParamPropEnabled, 0, 0) != kOfxStatOK ||
          parameters->paramDefine(params, kOfxParamTypePushButton, "no-op", &trigger) != kOfxStatOK ||
          (Animated && (parameters->paramDefine(params, kOfxParamTypePushButton,
                                                "reject-keys", &trigger) != kOfxStatOK ||
                        parameters->paramDefine(params, kOfxParamTypePushButton,
                                                "delete-later-keys", &trigger) != kOfxStatOK ||
                        parameters->paramDefine(params, kOfxParamTypePushButton,
                                                "delete-remaining-keys", &trigger) != kOfxStatOK)))
        return kOfxStatFailed;
      if constexpr (Animated) {
        OfxPropertySetHandle peer = nullptr;
        if (parameters->paramDefine(params, kOfxParamTypeBytes, "peer", &peer) != kOfxStatOK ||
            properties->propSetInt(peer, kOfxParamPropPersistant, 0, 1) != kOfxStatOK ||
            properties->propSetInt(peer, kOfxParamPropAnimates, 0, 1) != kOfxStatOK)
          return kOfxStatFailed;
        for (const char* button : {"copy-bytes-range", "copy-bytes-self", "clear-bytes"}) {
          if (parameters->paramDefine(params, kOfxParamTypePushButton, button, &trigger) != kOfxStatOK)
            return kOfxStatFailed;
        }
      }
      std::vector<unsigned char> buffer(10u * 1024 * 1024);
      for (size_t offset = 0; offset < buffer.size(); ++offset)
        buffer[offset] = static_cast<unsigned char>((offset + Seed) % 251);
      const OfxBytes value{buffer.data(), buffer.size()};
      // Both this view and the plugin allocation end with the action.
      return properties->propSetPointer(payload, kOfxParamPropDefault, 0,
                                        const_cast<OfxBytes*>(&value));
    }
    const auto paramHandle = [&](const char* name, OfxParamHandle& param, OfxPropertySetHandle* props = nullptr) {
      OfxParamSetHandle params = nullptr;
      return image->getParamSet(descriptor, &params) == kOfxStatOK &&
          parameters->paramGetHandle(params, name, &param, props) == kOfxStatOK;
    };
    const auto read = [&](const char* name, OfxBytes& value) {
      OfxParamHandle param = nullptr;
      return paramHandle(name, param) && parameters->paramGetValue(param, &value) == kOfxStatOK;
    };
    OfxPropertySetHandle props = nullptr;
    if (image->getPropertySet(descriptor, &props) != kOfxStatOK) return kOfxStatFailed;
    if (!std::strcmp(action, kOfxActionCreateInstance)) {
      OfxBytes value{};
      OfxParamSetHandle params = nullptr;
      OfxPropertySetHandle set = nullptr;
      if (!read("payload", value) || image->getParamSet(descriptor, &params) != kOfxStatOK ||
          parameters->paramSetGetPropertySet(params, &set) != kOfxStatOK ||
          properties->propSetInt(set, kOfxPropParamSetNeedsSyncing, 0, 1) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      auto facts = std::make_unique<InstanceFacts>();
      if (value.length) facts->startup = value.data[0];
      if (properties->propSetPointer(props, kOfxPropInstanceData, 0, facts.get()) != kOfxStatOK)
        return kOfxStatFailed;
      facts.release();
      return kOfxStatOK;
    }
    void* instance = nullptr;
    if (properties->propGetPointer(props, kOfxPropInstanceData, 0, &instance) != kOfxStatOK)
      return kOfxStatFailed;
    auto* facts = static_cast<InstanceFacts*>(instance);
    if (!std::strcmp(action, kOfxActionDestroyInstance)) {
      delete facts;
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxActionSyncPrivateData)) {
      if constexpr (Animated) return kOfxStatReplyDefault;
      OfxParamSetHandle params = nullptr;
      OfxParamHandle payload = nullptr, empty = nullptr;
      if (image->getParamSet(descriptor, &params) != kOfxStatOK ||
          parameters->paramGetHandle(params, "payload", &payload, nullptr) != kOfxStatOK ||
          parameters->paramGetHandle(params, "empty", &empty, nullptr) != kOfxStatOK) {
        return kOfxStatFailed;
      }

      // The clip has an unchanged empty value. Two provisional writes that
      // cancel each other must be visible inside Sync yet emit no project edit.
      const unsigned char marker[]{17, 31};
      const OfxBytes temporary{marker, sizeof(marker)};
      const OfxBytes reset{};
      OfxBytes seen{};
      if (parameters->paramSetValue(empty, &temporary) != kOfxStatOK ||
          !read("empty", seen) || seen.length != sizeof(marker) || seen.data[1] != marker[1] ||
          parameters->paramSetValue(empty, &reset) != kOfxStatOK ||
          !read("empty", seen) || seen.length != 0) {
        return kOfxStatFailed;
      }

      std::vector<unsigned char> proposed(10u * 1024 * 1024);
      for (size_t index = 0; index < proposed.size(); ++index) {
        proposed[index] = static_cast<unsigned char>((index + 17) % 251);
      }
      const OfxBytes value{proposed.data(), proposed.size()};
      if (parameters->paramSetValue(payload, &value) != kOfxStatOK) return kOfxStatFailed;
      std::fill(proposed.begin(), proposed.end(), 0xff);
      if (!read("payload", seen) || seen.length != proposed.size() || seen.data[0] != 17 ||
          seen.data[seen.length - 1] != (seen.length - 1 + 17) % 251) {
        return kOfxStatFailed;
      }
      // Reusing the observed candidate must succeed with the same grant.
      return parameters->paramSetValue(payload, &seen);
    }
    if (!std::strcmp(action, kOfxActionInstanceChanged)) {
      char* name = nullptr;
      char* reason = nullptr;
      if (properties->propGetString(inArgs, kOfxPropName, 0, &name) != kOfxStatOK || !name ||
          properties->propGetString(inArgs, kOfxPropChangeReason, 0, &reason) != kOfxStatOK || !reason)
        return kOfxStatFailed;
      if (!std::strcmp(name, "payload") || !std::strcmp(name, "empty")) {
        if (!std::strcmp(reason, kOfxChangeUserEdited)) ++facts->changes;
        if (!std::strcmp(reason, kOfxChangePluginEdited)) ++facts->pluginChanges;
      } else if (Animated && !std::strcmp(name, "copy-bytes-range")) {
        OfxParamHandle payload = nullptr, peer = nullptr;
        const OfxRangeD range{2.0, 4.0};
        unsigned int count = 0;
        OfxTime first = 0, last = 0;
        OfxBytes value{};
        if (!paramHandle("payload", payload) || !paramHandle("peer", peer) ||
            parameters->paramCopy(payload, peer, -1.0, &range) != kOfxStatOK ||
            parameters->paramGetNumKeys(payload, &count) != kOfxStatOK || count != 3 ||
            parameters->paramGetKeyTime(payload, 0, &first) != kOfxStatOK || first != 1.0 ||
            parameters->paramGetKeyTime(payload, 2, &last) != kOfxStatOK || last != 3.0 ||
            parameters->paramGetValueAtTime(payload, first, &value) != kOfxStatOK ||
            value.length != 1 || value.data[0] != 2)
          return kOfxStatFailed;
        return kOfxStatOK;
      } else if (Animated && !std::strcmp(name, "copy-bytes-self")) {
        OfxParamHandle peer = nullptr;
        const unsigned char marker = 17;
        const OfxBytes updated{&marker, 1};
        const OfxRangeD all{0, 0};
        unsigned int count = 0;
        OfxTime first = 0, last = 0;
        OfxBytes value{};
        if (!paramHandle("peer", peer) ||
            parameters->paramSetValueAtTime(peer, 2.0, &updated) != kOfxStatOK ||
            parameters->paramCopy(peer, peer, 0.5, &all) != kOfxStatOK ||
            parameters->paramGetNumKeys(peer, &count) != kOfxStatOK || count != 72 ||
            parameters->paramGetKeyTime(peer, 0, &first) != kOfxStatOK || first != 1.5 ||
            parameters->paramGetKeyTime(peer, 71, &last) != kOfxStatOK || last != 72.5 ||
            parameters->paramGetValueAtTime(peer, 2.5, &value) != kOfxStatOK ||
            value.length != 1 || value.data[0] != marker)
          return kOfxStatFailed;
        return kOfxStatOK;
      } else if (Animated && !std::strcmp(name, "clear-bytes")) {
        OfxParamHandle payload = nullptr, empty = nullptr;
        unsigned int count = 1;
        OfxBytes value{};
        if (!paramHandle("payload", payload) ||
            parameters->paramDeleteAllKeys(payload) != kOfxStatOK ||
            parameters->paramGetNumKeys(payload, &count) != kOfxStatOK || count != 0 ||
            parameters->paramGetValueAtTime(payload, -10.0, &value) != kOfxStatOK ||
            value.length != 1 || value.data[0] != 4 ||
            parameters->paramDeleteAllKeys(payload) != kOfxStatOK ||
            !paramHandle("empty", empty) ||
            parameters->paramCopy(empty, payload, 0.0, nullptr) != kOfxStatOK ||
            parameters->paramGetValue(empty, &value) != kOfxStatOK ||
            value.length != 1 || value.data[0] != 4)
          return kOfxStatFailed;
        return kOfxStatOK;
      } else if (Animated && (!std::strcmp(name, "delete-later-keys") ||
                              !std::strcmp(name, "delete-remaining-keys"))) {
        OfxParamHandle payload = nullptr;
        unsigned count = 0;
        OfxTime time = 0;
        if (!paramHandle("payload", payload) ||
            properties->propGetDouble(inArgs, kOfxPropTime, 0, &time) != kOfxStatOK ||
            parameters->paramGetNumKeys(payload, &count) != kOfxStatOK) return kOfxStatFailed;
        const bool removeAll = !std::strcmp(name, "delete-remaining-keys");
        const unsigned keep = removeAll ? 0 : 3;
        if (count != (removeAll ? 3u : 5u)) return kOfxStatFailed;
        while (count > keep) {
          const auto expected = count - 1;
          OfxTime key = 0;
          int index = 0;
          if (parameters->paramGetKeyTime(payload, static_cast<int>(count - 1), &key) != kOfxStatOK ||
              parameters->paramDeleteKey(payload, key) != kOfxStatOK ||
              parameters->paramDeleteKey(payload, key) != kOfxStatErrBadIndex ||
              parameters->paramGetKeyIndex(payload, key, 0, &index) != kOfxStatFailed ||
              parameters->paramGetNumKeys(payload, &count) != kOfxStatOK ||
              count != expected) return kOfxStatFailed;
        }
        OfxBytes left{}, right{};
        if (parameters->paramGetValueAtTime(payload, time, &left) != kOfxStatOK ||
            parameters->paramGetValueAtTime(payload, time + 3.0, &right) != kOfxStatOK ||
            left.length != 1 || left.data[0] != 1 || right.length != 1 || right.data[0] != 1)
          return kOfxStatFailed;
        return kOfxStatOK;
      } else if (Animated && (!std::strcmp(name, "apply-opaque") || !std::strcmp(name, "reject-keys"))) {
        OfxParamHandle payload = nullptr;
        if (!paramHandle("payload", payload)) return kOfxStatFailed;
        const unsigned char marker = 42;
        const OfxBytes replacement{&marker, 1}, empty{};
        // The first explicit key equals the held value. It still counts as
        // a key and stays visible alongside the second staged update.
        if (parameters->paramSetValueAtTime(payload, 4.0, &empty) != kOfxStatOK ||
            parameters->paramSetValueAtTime(payload, 6.0, &replacement) != kOfxStatOK) {
          return kOfxStatFailed;
        }
        if (!std::strcmp(name, "reject-keys")) {
          parameters->paramSetValueAtTime(payload, std::numeric_limits<double>::quiet_NaN(), &empty);
          return kOfxStatOK; // The host must discard the entire gesture.
        }
        unsigned int count = 0;
        int index = -1;
        OfxTime frame = 0;
        OfxBytes held{}, earlier{};
        if (parameters->paramGetNumKeys(payload, &count) != kOfxStatOK || count != 5 ||
            parameters->paramGetKeyIndex(payload, 6.0, 0, &index) != kOfxStatOK || index != 3 ||
            parameters->paramGetKeyTime(payload, 2, &frame) != kOfxStatOK || frame != 4.0 ||
            parameters->paramGetValueAtTime(payload, 8.0, &held) != kOfxStatOK ||
            held.length != 1 || held.data[0] != marker ||
            parameters->paramGetValueAtTime(payload, 4.0, &earlier) != kOfxStatOK || earlier.length)
          return kOfxStatFailed;
        return kOfxStatOK;
      } else if (!std::strcmp(name, "apply-opaque")) {
        OfxParamSetHandle params = nullptr;
        OfxPropertySetHandle set = nullptr;
        OfxParamHandle payload = nullptr;
        const unsigned char marker = 42;
        const OfxBytes replacement{&marker, 1};
        if (std::strcmp(reason, kOfxChangeUserEdited) != 0 ||
            image->getParamSet(descriptor, &params) != kOfxStatOK ||
            parameters->paramGetHandle(params, "payload", &payload, nullptr) != kOfxStatOK ||
            parameters->paramSetGetPropertySet(params, &set) != kOfxStatOK ||
            properties->propSetInt(set, kOfxPropParamSetNeedsSyncing, 0, 0) != kOfxStatOK) {
          return kOfxStatFailed;
        }
        return parameters->paramSetValue(payload, &replacement);
      } else if (!std::strcmp(name, "disabled")) {
        return kOfxStatFailed;
      }
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxImageEffectActionRender)) {
      double time = 0;
      OfxImageClipHandle output = nullptr;
      OfxPropertySetHandle raster = nullptr;
      OfxBytes first{}, second{}, third{};
      OfxParamHandle payload = nullptr, empty = nullptr;
      OfxPropertySetHandle payloadProps = nullptr;
      if (!paramHandle("payload", payload, &payloadProps) || !paramHandle("empty", empty) ||
          properties->propGetDouble(inArgs, kOfxPropTime, 0, &time) != kOfxStatOK)
        return kOfxStatFailed;
      if constexpr (Animated) {
        int animating = 0;
        unsigned keys = 0;
        if (properties->propGetInt(payloadProps, kOfxParamPropIsAnimating, 0, &animating) != kOfxStatOK ||
            parameters->paramGetNumKeys(payload, &keys) != kOfxStatOK ||
            (animating ? keys != 3u && keys != 5u : keys != 0u))
          return kOfxStatFailed;
        if (animating) {
          double key = -1;
          int index = -1;
          if (parameters->paramGetKeyTime(payload, 1, &key) != kOfxStatOK || key != 2.0 ||
              parameters->paramGetKeyIndex(payload, key, 0, &index) != kOfxStatOK || index != 1)
            return kOfxStatFailed;
        }
        const unsigned char sentinel = 'x';
        OfxBytes invalid{&sentinel, 1};
        if (parameters->paramGetValueAtTime(payload, std::numeric_limits<double>::quiet_NaN(), &invalid) != kOfxStatErrValue ||
            invalid.length != 1 || invalid.data != &sentinel ||
            parameters->paramGetValueAtTime(payload, time + 0.75, &third) != kOfxStatOK ||
            parameters->paramGetValueAtTime(payload, time - 0.75, &first) != kOfxStatOK ||
            parameters->paramGetValueAtTime(payload, time, &second) != kOfxStatOK)
          return kOfxStatFailed;
      } else if (parameters->paramGetValueAtTime(payload, time, &first) != kOfxStatOK ||
                 parameters->paramGetValueAtTime(empty, time, &second) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      if (image->clipGetHandle(descriptor, kOfxImageEffectOutputClipName, &output, nullptr) != kOfxStatOK ||
          image->clipGetImage(output, time, nullptr, &raster) != kOfxStatOK)
        return kOfxStatFailed;
      void* data = nullptr;
      int bounds[4]{}, rowBytes = 0;
      const bool valid =
          properties->propGetPointer(raster, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
          properties->propGetIntN(raster, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
          properties->propGetInt(raster, kOfxImagePropRowBytes, 0, &rowBytes) == kOfxStatOK;
      if (valid) {
        const auto marker = [](OfxBytes bytes) { return bytes.length ? float(bytes.data[0]) : 0.f; };
        const OfxRGBAColourF color = Animated
            ? OfxRGBAColourF{marker(first), marker(second), marker(third), 1.f}
            : OfxRGBAColourF{marker(first), marker(second) + float(facts->pluginChanges) / 256.f,
                             float(facts->startup) + float(facts->changes) / 256.f, 1.f};
        auto* firstRow = static_cast<unsigned char*>(data);
        for (int y = bounds[1]; y < bounds[3]; ++y) {
          auto* row = reinterpret_cast<OfxRGBAColourF*>(
              firstRow + static_cast<std::ptrdiff_t>(y - bounds[1]) * rowBytes);
          std::fill_n(row, bounds[2] - bounds[0], color);
        }
      }
      image->clipReleaseImage(raster);
      return valid ? kOfxStatOK : kOfxStatFailed;
    }
    return kOfxStatReplyDefault;
  } catch (...) {
    return kOfxStatFailed;
  }
}

OfxPlugin plugins[] = {
#ifdef MONDRIAN_BYTES_CURVE_PROBE
    {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.bytes-curve", 1, 0, setHost, run<7, true>},
#else
    {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.bytes-default-a", 1, 0, setHost, run<7>},
    {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.bytes-default-b", 1, 0, setHost, run<23>},
#endif
};
} // namespace

OfxExport int OfxGetNumberOfPlugins() { return sizeof(plugins) / sizeof(plugins[0]); }
OfxExport OfxPlugin* OfxGetPlugin(int index) {
  return index >= 0 && index < OfxGetNumberOfPlugins() ? &plugins[index] : nullptr;
}
