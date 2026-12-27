// Exercise the real HostSupport parameter and property suites.
#include "ofxCore.h"
#include "ofxhParam.h"
#include "ofxhPropertySuite.h"
#include "render.h"

#include <algorithm>
#include <array>
#include <cstdio>
#include <limits>
#include <memory>
#include <stdexcept>
#include <utility>
#include <vector>

namespace {
namespace Param = OFX::Host::Param;
namespace Property = OFX::Host::Property;

class DescriptorSet final : public Param::SetDescriptor {
  Property::Set properties;
public:
  Property::Set& getParamSetProps() override { return properties; }
};

void require(bool condition, const char* reason) {
  if (!condition) throw std::runtime_error(reason);
}

void runDefaults() {
  const auto& parameters = *static_cast<const OfxParameterSuiteV1*>(Param::GetSuite(1));
  const auto& properties = *static_cast<const OfxPropertySuiteV1*>(Property::GetSuite(1));
  const auto offeredDefault = [&](OfxPropertySetHandle param, const char* reason) {
    void* result = nullptr;
    require(properties.propGetPointer(param, kOfxParamPropDefault, 0, &result) == kOfxStatOK, reason);
    return static_cast<const OfxBytes*>(result);
  };
  DescriptorSet descriptors;
  OfxPropertySetHandle large = nullptr, small = nullptr, extra = nullptr;
  require(parameters.paramDefine(descriptors.getParamSetHandle(), kOfxParamTypeBytes,
                                  "large", &large) == kOfxStatErrUnsupported,
          "declared Bytes without a host grant");
  require(!large && descriptors.getParamList().empty(), "refusal changed the descriptor set");

  // The released SDK's Custom example uses a ten-MiB Bytes value.
  constexpr std::size_t largeSize = 10 * 1024 * 1024;
  const std::array<unsigned char, 4> smallValue{0, 0xfe, 1, 0xff};
  descriptors.offerBytesStorage(largeSize + smallValue.size());
  for (const auto& item : std::array{
           std::pair{"large", &large}, std::pair{"small", &small}, std::pair{"extra", &extra}}) {
    require(parameters.paramDefine(descriptors.getParamSetHandle(), kOfxParamTypeBytes,
                                    item.first, item.second) == kOfxStatOK,
            "host grant did not admit Bytes");
  }
  int animates = 1;
  require(properties.propGetInt(large, kOfxParamPropAnimates, 0, &animates) == kOfxStatOK &&
              animates == 0 && !offeredDefault(large, "fresh Bytes default"),
          "Bytes have a null static default");
  {
    std::vector<unsigned char> scratch(largeSize);
    for (std::size_t index = 0; index < scratch.size(); ++index) {
      scratch[index] = static_cast<unsigned char>(index);
    }
    OfxBytes input{scratch.data(), scratch.size()};
    require(properties.propSetPointer(large, kOfxParamPropDefault, 0, &input) == kOfxStatOK,
            "ten-MiB default was refused");
    const auto* owned = offeredDefault(large, "ten-MiB default");
    require(owned && owned != &input && owned->data != input.data, "borrowed plugin memory");
    std::fill(scratch.begin(), scratch.end(), 0xff);
    input = {};
  }
  const auto* original = offeredDefault(large, "default after plugin release");
  require(original && original->length == largeSize, "lost the length of the owned default");
  for (std::size_t index = 0; index < original->length; ++index) {
    require(original->data[index] == static_cast<unsigned char>(index), "lost opaque data");
  }
  auto clone = std::make_unique<Param::Descriptor>(*descriptors.getParams().at("large"));
  const auto* cloned = offeredDefault(clone->getPropHandle(), "cloned default");
  require(cloned && cloned != original && cloned->data == original->data, "clone ownership");

  OfxBytes exact{smallValue.data(), smallValue.size()};
  void* incoming[] = {&exact};
  require(properties.propSetPointerN(small, kOfxParamPropDefault, 1, incoming) == kOfxStatOK,
          "pointer array should use the same owning setter");
  OfxBytes bad{nullptr, 1};
  require(properties.propSetPointer(small, kOfxParamPropDefault, 0, &bad) == kOfxStatErrValue,
          "nonempty Bytes with a null source was admitted");
  const auto* retained = offeredDefault(small, "prior value after refused replacement");
  require(retained && retained->length == smallValue.size() &&
              std::equal(smallValue.begin(), smallValue.end(), retained->data),
          "refusal changed a prior default");

  OfxBytes one{smallValue.data(), 1};
  require(properties.propSetPointer(extra, kOfxParamPropDefault, 0, &one) == kOfxStatErrMemory,
          "another parameter exceeded the shared grant");
  require(properties.propReset(large, kOfxParamPropDefault) == kOfxStatOK &&
              !offeredDefault(large, "reset original default"),
          "reset did not restore the null default");
  require(cloned->length == largeSize && cloned->data[128] == 128,
          "reset invalidated the cloned descriptor's data");
  require(properties.propSetPointer(extra, kOfxParamPropDefault, 0, &one) == kOfxStatErrMemory,
          "live clone no longer charged the grant");
  clone.reset();
  require(!offeredDefault(extra, "refused default must remain null") &&
              properties.propSetPointer(extra, kOfxParamPropDefault, 0, &one) == kOfxStatOK,
          "final clone release did not reclaim the grant");
  OfxBytes empty{nullptr, 0};
  require(properties.propSetPointer(extra, kOfxParamPropDefault, 0, &empty) == kOfxStatOK,
          "explicit empty default was rejected");
  const auto* emptyDefault = offeredDefault(extra, "explicit empty default");
  require(emptyDefault && emptyDefault->length == 0, "empty value did not round-trip");
}

class InstanceSet final : public Param::SetInstance {
  Property::Set properties;

  class Instance final : public Param::BytesInstance {
    const InstanceSet& owner;

    bool permitsBytesWrite() const override { return owner.writesAllowed; }

  public:
    Instance(Param::Descriptor& descriptor, InstanceSet& set)
        : BytesInstance(descriptor, set), owner(set) {}
  };

public:
  bool writesAllowed = true;
  unsigned notifications = 0;

  Property::Set& getParamSetProps() override { return properties; }
  void paramChangedByPlugin(Param::Instance*) override { ++notifications; }
  Param::Instance* newParam(const std::string&, Param::Descriptor& descriptor) override {
    return new Instance(descriptor, *this);
  }
  OfxStatus editBegin(const std::string&) override { return kOfxStatErrUnsupported; }
  OfxStatus editEnd() override { return kOfxStatErrUnsupported; }
};

void runInstances() {
  const auto& parameters = *static_cast<const OfxParameterSuiteV1*>(Param::GetSuite(1));
  const auto& properties = *static_cast<const OfxPropertySuiteV1*>(Property::GetSuite(1));
  const std::array<unsigned char, 4> initial{0xfd, 0, 1, 0xff};
  constexpr std::size_t payloadSize = 10 * 1024 * 1024;
  DescriptorSet descriptors;
  descriptors.offerBytesStorage(payloadSize + initial.size());
  OfxPropertySetHandle metadata = nullptr;
  require(parameters.paramDefine(descriptors.getParamSetHandle(), kOfxParamTypeBytes,
                                  "blob", &metadata) == kOfxStatOK,
          "could not define the instance's Bytes parameter");
  OfxBytes seed{initial.data(), initial.size()};
  require(properties.propSetPointer(metadata, kOfxParamPropDefault, 0, &seed) == kOfxStatOK,
          "could not set the instance default");
  auto& descriptor = *descriptors.getParams().at("blob");

  InstanceSet first, second;
  for (auto* owner : {&first, &second}) {
    auto value = std::unique_ptr<Param::Instance>(owner->newParam("blob", descriptor));
    require(owner->addParam("blob", value.get()) == kOfxStatOK, "could not bind the instance");
    value.release();
  }
  auto handle = [&](InstanceSet& owner) {
    OfxParamHandle param = nullptr;
    require(parameters.paramGetHandle(owner.getParamSetHandle(), "blob", &param, nullptr) == kOfxStatOK &&
                param,
            "could not acquire the instance handle");
    return param;
  };
  const auto a = handle(first);
  const auto b = handle(second);
  OfxBytes firstValue{}, secondValue{};
  require(parameters.paramGetValue(a, &firstValue) == kOfxStatOK &&
              parameters.paramGetValue(b, &secondValue) == kOfxStatOK &&
              firstValue.length == initial.size() && firstValue.data == secondValue.data &&
              std::equal(initial.begin(), initial.end(), firstValue.data),
          "both instances should borrow the same immutable default");

  const OfxBytes empty{nullptr, 0};
  first.writesAllowed = false;
  require(parameters.paramSetValue(a, &empty) == kOfxStatErrUnsupported &&
              first.notifications == 0,
          "a write escaped its owning action");
  first.writesAllowed = true;
  const OfxTime otherTime = 7.25;
  require(parameters.paramSetValueAtTime(a, otherTime, &empty) == kOfxStatErrUnsupported &&
              first.notifications == 0,
          "an unsupported keyed write changed the static value");

  {
    std::vector<unsigned char> callerOwned(payloadSize);
    for (std::size_t index = 0; index < callerOwned.size(); ++index) {
      callerOwned[index] = static_cast<unsigned char>(index);
    }
    const OfxBytes input{callerOwned.data(), callerOwned.size()};
    require(parameters.paramSetValue(a, &input) == kOfxStatOK && first.notifications == 1,
            "the instance could not acquire ten MiB with the shared default charged once");
    require(parameters.paramGetValue(a, &firstValue) == kOfxStatOK &&
                firstValue.data != input.data,
            "the instance borrowed the plugin's setter buffer");
    std::fill(callerOwned.begin(), callerOwned.end(), 0xff);
  }
  require(parameters.paramGetValueAtTime(a, otherTime, &firstValue) == kOfxStatOK &&
              firstValue.length == payloadSize,
          "static Bytes changed across finite time queries");
  for (std::size_t index = 0; index < firstValue.length; ++index) {
    require(firstValue.data[index] == static_cast<unsigned char>(index), "setter lost opaque data");
  }
  require(parameters.paramGetValue(b, &secondValue) == kOfxStatOK &&
              secondValue.length == initial.size() &&
              std::equal(initial.begin(), initial.end(), secondValue.data),
          "editing one instance changed its sibling's default");

  const OfxBytes one{initial.data(), 1};
  require(parameters.paramSetValue(b, &one) == kOfxStatErrMemory && second.notifications == 0,
          "sibling instance exceeded the shared grant");
  const OfxBytes invalid{nullptr, 1};
  require(parameters.paramSetValue(a, &invalid) == kOfxStatErrValue && first.notifications == 1,
          "malformed instance value changed the native revision");
  OfxBytes unchanged = firstValue;
  require(parameters.paramGetValueAtTime(a, std::numeric_limits<OfxTime>::quiet_NaN(),
                                          &unchanged) == kOfxStatErrValue &&
              unchanged.length == payloadSize && unchanged.data == firstValue.data,
          "invalid time query wrote its output");
  unsigned keys = 1;
  require(parameters.paramGetNumKeys(a, &keys) == kOfxStatOK && keys == 0,
          "a static Bytes value should have no keys");

  require(parameters.paramSetValue(a, &empty) == kOfxStatOK && first.notifications == 2 &&
              parameters.paramGetValue(a, &firstValue) == kOfxStatOK &&
              !firstValue.data && firstValue.length == 0,
          "clearing Bytes did not publish the empty value");
  require(parameters.paramSetValue(b, &one) == kOfxStatOK && second.notifications == 1,
          "clearing the original instance did not release its grant");
}

void runSession(const char* binary, const char* bundle) {
  constexpr size_t payloadSize = 10 * 1024 * 1024;
  struct Session {
    MondrianOpenFxSession* owner = nullptr;
    ~Session() { mondrian_openfx_session_destroy(owner); }
  } session;

  std::array<float, 4> input{0, 0, 0, 1};
  std::array<float, 4> output{};
  MondrianOpenFxFrameInfo frame{};
  frame.width = frame.project_width = 1;
  frame.height = frame.project_height = 1;
  frame.pixel_aspect_ratio = frame.project_pixel_aspect_ratio = 1;
  frame.render_scale[0] = frame.render_scale[1] = 1;
  frame.frame_rate = 24;
  frame.last_frame = 8;

  MondrianOpenFxSessionOptions options{};
  options.callback_workers = 1;
  // Ten MiB of descriptor defaults, one live replacement and room to stage
  // one more ten-MiB value while the original instance remains untouched.
  options.parameter_bytes_budget = 3 * payloadSize;
  const std::array<uint8_t, 16> imageNamespace{1};
  const auto parameter = [](const char* name, const void* data, size_t length) {
    MondrianOpenFxParameter value{};
    value.name = name;
    value.kind = MONDRIAN_OPENFX_PARAMETER_BYTES;
    value.payload = data;
    value.payload_length = length;
    return value;
  };

  std::vector<unsigned char> first(payloadSize, 9);
  auto initial = parameter("payload", first.data(), first.size());
  require(mondrian_openfx_session_create(binary, bundle, "org.mondrian.fixture.bytes-default-a", 1, 0, 0,
      imageNamespace.data(), input.data(), sizeof(input), &frame, &initial, 1, &options,
      &session.owner, nullptr, nullptr) == 0,
      "native session did not accept Bytes during startup");
  std::fill(first.begin(), first.end(), 0xff);
  const auto report = std::make_unique<MondrianOpenFxRenderReport>();
  const auto render = [&](const MondrianOpenFxParameter* values, int count, int status) {
    require(mondrian_openfx_session_render(session.owner, input.data(), output.data(), sizeof(input),
        &frame, values, count, report.get(), nullptr, nullptr) == status,
        "native Bytes render returned the wrong status");
  };

  render(nullptr, 0, 0);
  require(output == std::array<float, 4>{9, 0, 9, 1}, "Create did not observe the owned startup value");
  require(report->retained_parameter_bytes == 2 * payloadSize,
          "settled startup must charge only the default and installed value");

  std::vector<unsigned char> duplicate(payloadSize, 9);
  auto repeated = parameter("payload", duplicate.data(), duplicate.size());
  render(&repeated, 1, 0);
  require(output == std::array<float, 4>{9, 0, 9, 1}, "same content notified or changed the instance");
  require(report->retained_parameter_bytes == 2 * payloadSize,
          "repeated content must not retain another copy");

  std::vector<unsigned char> next(payloadSize, 11);
  const MondrianOpenFxParameter tooLarge[]{
      parameter("empty", first.data(), first.size()), parameter("payload", next.data(), next.size())};
  render(tooLarge, 2, 4);
  render(nullptr, 0, 0);
  require(output == std::array<float, 4>{9, 0, 9, 1},
          "rejected batch changed a Bytes value or issued a notification");

  const auto empty = parameter("payload", nullptr, 0);
  render(&empty, 1, 0);
  require(output == std::array<float, 4>{0, 0, 9 + 1.f / 256, 1},
          "an explicit empty value was not installed and notified");

  const auto newer = parameter("payload", next.data(), next.size());
  render(&newer, 1, 0);
  require(output == std::array<float, 4>{11, 0, 9 + 2.f / 256, 1},
          "the new Bytes value did not survive the freed grant or notify once");
  ++frame.frame;
  render(nullptr, 0, 0);
  require(output == std::array<float, 4>{11, 0, 9 + 2.f / 256, 1},
          "a later frame without a replacement did not preserve Bytes");

  struct Capture {
    bool accept = false;
    unsigned calls = 0;
    std::vector<unsigned char> value;
  } capture;
  const auto emitOther = [](void*, const char*, size_t, int, const double*, const void*, size_t, const double*) {
    return 0;
  };
  const auto emitBytes = [](void* context, const char* name, size_t nameSize,
                            const double* time, int kind, const unsigned char* data, size_t size) {
    auto& result = *static_cast<Capture*>(context);
    ++result.calls;
    if (!result.accept || time || kind != MONDRIAN_OPENFX_BYTES_SET ||
        std::string_view(name, nameSize) != "payload" ||
        !data || size != result.value.size()) return 0;
    std::copy_n(data, size, result.value.begin());
    return 1;
  };
  const auto sync = [&](MondrianOpenFxBytesEditEmit receiver, int expected) {
    int reported = 0;
    auto& feedback = report->feedback;
    const auto status = mondrian_openfx_session_capture_private_state(
        session.owner, &capture, emitOther, receiver, &feedback, &reported);
    require(status == expected && reported == 1, "native Bytes sync returned the wrong status");
  };

  sync(nullptr, kOfxStatReplyDefault);
  require(capture.calls == 0, "an unnegotiated Bytes proposal was published");
  sync(emitBytes, MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED);
  require(capture.calls == 1, "a rejected proposal did not reach the Bytes sink");
  render(nullptr, 0, 0);
  require(output[0] == 11 && output[1] == 4.f / 256,
          "rejected capture changed committed Bytes or lost its plugin notifications");

  capture.accept = true;
  capture.value.resize(payloadSize);
  sync(emitBytes, kOfxStatOK);
  require(capture.calls == 2, "private sync emitted extra Bytes changes");
  for (size_t index = 0; index < capture.value.size(); ++index) {
    require(capture.value[index] == (index + 17) % 251, "native Bytes proposal lost payload data");
  }
  render(nullptr, 0, 0);
  require(output[0] == 11 && output[1] == 8.f / 256,
          "accepted capture committed prematurely or lost its plugin notifications");

  auto confirmed = parameter("payload", capture.value.data(), capture.value.size());
  confirmed.viewer_edit_confirmed = 2;
  render(&confirmed, 1, 0);
  require(output == std::array<float, 4>{17, 8.f / 256, 9 + 2.f / 256, 1},
          "confirmed private Bytes replay notified twice or used the wrong value");
  sync(emitBytes, kOfxStatReplyDefault);
  require(capture.calls == 2, "confirmed private Bytes did not clear the dirty flag");

  const auto press = [&](std::string_view name, int expected) {
    int reported = 0;
    auto& feedback = report->feedback;
    const auto status = mondrian_openfx_session_press_button(
        session.owner, name.data(), name.size(), &capture, emitOther, emitBytes, &feedback, &reported);
    require(status == expected && reported == 1, "native PushButton returned the wrong status");
  };
  press("missing", kOfxStatErrValue);
  press("payload", kOfxStatErrValue);
  press("disabled", kOfxStatErrUnsupported);
  require(capture.calls == 2, "an invalid PushButton emitted private state");

  capture.value.resize(1);
  press("apply-opaque", kOfxStatOK);
  require(capture.calls == 3 && capture.value[0] == 42,
          "PushButton lost its private Bytes side effect");
  render(nullptr, 0, 0);
  require(output == std::array<float, 4>{17, 9.f / 256, 9 + 2.f / 256, 1},
          "PushButton published its side effect before author confirmation");
  auto buttonValue = parameter("payload", capture.value.data(), capture.value.size());
  buttonValue.viewer_edit_confirmed = 2;
  render(&buttonValue, 1, 0);
  require(output == std::array<float, 4>{42, 9.f / 256, 9 + 2.f / 256, 1},
          "confirmed PushButton value did not reach the existing instance");
  require(report->retained_parameter_bytes == payloadSize + 1,
          "a settled smaller replacement must release the old allocation");
}

void runCurveSession(const char* binary, const char* bundle) {
  struct Keys {
    std::array<unsigned char, 2> first{13, 0xff};
    std::array<unsigned char, 1> last{27};
  } keys;
  struct Session {
    MondrianOpenFxSession* owner = nullptr;
    ~Session() { mondrian_openfx_session_destroy(owner); }
  } session;
  const std::array<float, 4> source{0, 0, 0, 1};
  std::array<float, 4> output{};
  MondrianOpenFxFrameInfo frame{};
  frame.width = frame.project_width = 1;
  frame.height = frame.project_height = 1;
  frame.pixel_aspect_ratio = frame.project_pixel_aspect_ratio = 1;
  frame.render_scale[0] = frame.render_scale[1] = 1;
  frame.frame_rate = 24;
  frame.last_frame = 8;

  MondrianOpenFxParameter parameter{};
  parameter.name = "payload";
  parameter.kind = MONDRIAN_OPENFX_PARAMETER_BYTES;
  parameter.query_mode = 2;
  parameter.query_revision = 1;
  parameter.query_context = &keys;
  parameter.query = [](const void* ctx, int op, double time, double, int key,
                       int direction, MondrianOpenFxQueryResult* result) {
    const auto& values = *static_cast<const Keys*>(ctx);
    *result = {};
    if (op == 0) {
      if (time < 2) {
        result->bytes_value = values.first.data();
        result->bytes_length = values.first.size();
      } else if (time >= 4) {
        result->bytes_value = values.last.data();
        result->bytes_length = values.last.size();
      }
    } else if (op == 3) {
      result->key_count = 3;
    } else if (op == 4 && key >= 0 && key < 3) {
      result->key_time = 2.0 * key;
    } else if (op == 5 && direction == 0 && time == 2.0) {
      result->key_index = 1;
    } else {
      return kOfxStatErrBadIndex;
    }
    return kOfxStatOK;
  };
  parameter.payload = keys.first.data();
  parameter.payload_length = keys.first.size();
  MondrianOpenFxSessionOptions options{};
  options.callback_workers = 1;
  options.parameter_bytes_budget = MONDRIAN_OPENFX_MAX_PARAMETER_BYTES;
  const std::array<uint8_t, 16> imageNamespace{2};
  require(mondrian_openfx_session_create(binary, bundle, "org.mondrian.fixture.bytes-curve",
      1, 0, 0, imageNamespace.data(), source.data(), sizeof(source), &frame,
      &parameter, 1, &options, &session.owner, nullptr, nullptr) == 0,
      "native session did not accept an immutable Bytes query source");
  const auto report = std::make_unique<MondrianOpenFxRenderReport>();
  uint64_t nativeOwner = 0;
  const auto render = [&](double time, bool animated, std::array<float, 4> expected) {
    frame.frame = time;
    require(mondrian_openfx_session_render(session.owner, source.data(), output.data(), sizeof(output),
        &frame, animated ? &parameter : nullptr, animated ? 1 : 0, report.get(), nullptr, nullptr) == 0,
        "native Bytes curve render failed");
    require(output == expected, "Bytes query did not retain the expected held values");
    if (!nativeOwner) nativeOwner = report->feedback.owner;
    require(report->feedback.owner == nativeOwner, "query replaced the native owner");
  };
  render(1.5, true, {13, 13, 0, 1});
  parameter.payload = nullptr;
  parameter.payload_length = 0;
  render(3.5, true, {0, 0, 27, 1});
  parameter.payload = keys.last.data();
  parameter.payload_length = keys.last.size();
  render(4.0, true, {0, 27, 27, 1});
  parameter.payload = keys.first.data();
  parameter.payload_length = keys.first.size();
  render(0.25, true, {13, 13, 13, 1});
  render(0.25, false, {13, 13, 13, 1});
}
void runCustomDescription(const char* binary, const char* bundle) {
  struct Parameters {
    bool animatedData = false;
    bool staticData = false;
  } parameters;
  std::array<char, 256> label{};
  size_t size = 0;
  int order = -1;
  auto notices = std::make_unique<MondrianOpenFxDescribeNotices>();
  const auto parameter = [](void* context, const MondrianOpenFxParameterInfo* info) {
    auto& captured = *static_cast<Parameters*>(context);
    const std::string_view name(info->name, info->name_length);
    if (info->kind == MONDRIAN_OPENFX_PARAMETER_BYTES) {
      if (name == "data") captured.animatedData = info->can_animate && info->persistent;
      if (name == "big_data") captured.staticData = !info->can_animate && info->persistent;
    }
    return 0;
  };
  const auto clip = [](void*, const MondrianOpenFxClipInfo*) { return 0; };
  const auto status = mondrian_openfx_describe_with_clips(
      binary, bundle, "uk.co.thefoundry.CustomParamPlugin", 2, 0, 0,
      label.data(), label.size(), &size, parameter, clip, &parameters, notices.get(), &order,
       1, MONDRIAN_OPENFX_RENDER_CPU, MONDRIAN_OPENFX_MAX_PARAMETER_BYTES, nullptr, nullptr, nullptr);
  if (status != 0) std::fprintf(stderr, "official Custom native Describe returned %d\n", status);
  require(status == 0 && parameters.animatedData && parameters.staticData,
          "official Custom Describe did not admit animated and static Bytes");
}

void runCustomIdentity(const char* binary, const char* bundle) {
  struct Session {
    MondrianOpenFxSession* owner = nullptr;
    ~Session() { mondrian_openfx_session_destroy(owner); }
  } session;
  const std::array<float, 16> source{1, 0, 0, 1, 2, 0, 0, 1, 3, 0, 0, 1, 4, 0, 0, 1};
  MondrianOpenFxFrameInfo frame{};
  frame.width = frame.project_width = 2;
  frame.height = frame.project_height = 2;
  frame.source_alpha = MONDRIAN_OPENFX_ALPHA_PREMULTIPLIED;
  frame.pixel_aspect_ratio = frame.project_pixel_aspect_ratio = 1;
  frame.render_scale[0] = frame.render_scale[1] = 1;
  frame.frame_rate = 24;
  frame.first_frame = 0;
  frame.frame = 4;
  frame.last_frame = 8;
  MondrianOpenFxSessionOptions options{};
  options.callback_workers = 1;
  options.overlay = MONDRIAN_OPENFX_OVERLAY_ADVERTISE_V2;
  options.parameter_bytes_budget = MONDRIAN_OPENFX_MAX_PARAMETER_BYTES;
  const std::array<uint8_t, 16> imageNamespace{3};
  const auto created = mondrian_openfx_session_create(binary, bundle, "uk.co.thefoundry.CustomParamPlugin",
      2, 0, 0, imageNamespace.data(), source.data(), sizeof(source), &frame,
      nullptr, 0, &options, &session.owner, nullptr, nullptr);
  if (created != 0) std::fprintf(stderr, "official Custom create returned %d\n", created);
  require(created == 0, "official Custom native instance could not start");

  struct Target {
    std::array<float, 16> pixels{};
    bool deny = false;
    int calls = 0;
  } output;
  const auto acquire = [](const void* context, const MondrianOpenFxOutputImageSpec* spec,
                          void** data, size_t, size_t* capacity) {
    auto& target = *static_cast<Target*>(const_cast<void*>(context));
    ++target.calls;
    if (target.deny) return 0;
    if (spec->bytes > sizeof(target.pixels) || spec->depth != MONDRIAN_OPENFX_DEPTH_FLOAT) return -1;
    *data = target.pixels.data();
    *capacity = sizeof(target.pixels);
    return 1;
  };
  const auto report = std::make_unique<MondrianOpenFxRenderReport>();
  const auto execute = [&](const int* region, int completion) {
    MondrianOpenFxOutputTargetProvider target{&output, acquire, region};
    MondrianOpenFxOutputImageSpec image{};
    const auto status = mondrian_openfx_session_render_image(
        session.owner, source.data(), sizeof(source), &frame, nullptr, 0, report.get(),
        nullptr, nullptr, nullptr, 0, nullptr, nullptr, 0, &target, &image);
    if (status != 0) std::fprintf(stderr, "official Custom image render returned %d\n", status);
    require(status == 0 && report->completion == completion, "official Custom identity image failed");
    return image;
  };
  output.deny = true;
  execute(nullptr, MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED);
  require(output.calls == 1 && output.pixels[0] == 0, "refused identity wrote output");
  output.deny = false;
  auto image = execute(nullptr, MONDRIAN_OPENFX_RENDER_IMAGE);
  require(image.bytes == sizeof(source) && output.pixels == source, "identity did not publish full Source");
  const int region[]{0, 0, 1, 2};
  image = execute(region, MONDRIAN_OPENFX_RENDER_IMAGE);
  require(image.bytes == sizeof(float) * 8 && output.pixels[0] == 1 && output.pixels[4] == 3,
          "identity did not publish correctly packed Source rows");
}
}

int main(int count, char** arguments) {
  try {
    runDefaults();
    runInstances();
    if (count == 3 || count == 5 || count == 7) {
      runSession(arguments[1], arguments[2]);
      std::puts("OpenFX native Bytes session: startup, staged rejection, consecutive frames, private sync and PushButton passed");
    }
    if (count == 5 || count == 7) {
      runCurveSession(arguments[3], arguments[4]);
      std::puts("OpenFX native Bytes query: forward, backward, empty, key inspection and retirement passed");
    }
    if (count == 7) {
      runCustomDescription(arguments[5], arguments[6]);
      runCustomIdentity(arguments[5], arguments[6]);
      std::puts("OpenFX official Custom: Bytes Describe and full/regional identity passed");
    }
    std::puts("OpenFX Bytes parameters: owning defaults and instance reads/writes with 10 MiB passed");
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr, "%s\n", error.what());
    return 1;
  }
}
