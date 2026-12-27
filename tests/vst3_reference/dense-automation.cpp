// Independent SDK-host PCM and controller facts for published 4K EQ 2.
#include "pluginterfaces/vst/ivstaudioprocessor.h"
#include "public.sdk/source/vst/hosting/hostclasses.h"
#include "public.sdk/source/vst/hosting/module.h"
#include "public.sdk/source/vst/hosting/parameterchanges.h"
#include "public.sdk/source/vst/hosting/plugprovider.h"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdint>
#include <fstream>
#include <iomanip>
#include <iterator>
#include <limits>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

using namespace Steinberg;
using namespace Steinberg::Vst;

constexpr int Block = 64;
constexpr int Frames = 4096;

static void check(bool ok, const char* context) {
    if (!ok)
        throw std::runtime_error(context);
}

static float gain_at(int sample) {
    return 0.375f + float(sample % 96) / 384.0f;
}

struct Rendered {
    std::vector<float> pcm;
    int latency;
};

struct RenderPlan {
    std::vector<int> partition;
    int max_block = Block;
    int frames = Frames;
    int32 process_mode = kRealtime;
    bool aligned = false;
};

static Rendered render(const std::string& path, const RenderPlan& plan, bool terminal_only) {
    std::string error;
    const auto module = VST3::Hosting::Module::create(path, error);
    if (!module)
        throw std::runtime_error(error);
    const auto& factory = module->getFactory();
    const auto classes = factory.classInfos();
    const auto info = std::find_if(classes.begin(), classes.end(), [](const auto& candidate) {
        return candidate.category() == kVstAudioEffectClass;
    });
    check(info != classes.end(), "plugin class");
    auto provider = owned(new PlugProvider(factory, *info, true));
    OPtr<IComponent> component = provider->getComponent();
    check(component != nullptr, "component");
    FUnknownPtr<IAudioProcessor> processor(component);
    check(processor != nullptr, "processor");
    OPtr<IEditController> controller = provider->getController();
    check(controller != nullptr, "controller");
    ParamID gain = kNoParamId;
    for (int32 i = 0; i < controller->getParameterCount(); ++i) {
        ParameterInfo p{};
        check(controller->getParameterInfo(i, p) == kResultOk, "parameter info");
        if (std::u16string(p.title) == u"Output Gain") {
            gain = p.id;
            check(p.stepCount == 0 && (p.flags & ParameterInfo::kCanAutomate), "continuous Gain");
        }
    }
    check(gain != kNoParamId, "published Output Gain");
    SpeakerArrangement stereo = SpeakerArr::kStereo;
    check(processor->setBusArrangements(&stereo, 1, &stereo, 1) == kResultOk, "stereo");
    check(component->activateBus(kAudio, kInput, 0, true) == kResultOk, "input");
    check(component->activateBus(kAudio, kOutput, 0, true) == kResultOk, "output");
    ProcessSetup setup{plan.process_mode, kSample32, plan.max_block, 48000};
    check(processor->setupProcessing(setup) == kResultOk, "setup");
    check(component->setActive(true) == kResultOk, "activate");
    const auto start = processor->setProcessing(true);
    check(start == kResultOk || start == kNotImplemented, "start");

    const auto latency = processor->getLatencySamples();
    check(latency <= 1024, "reference latency exceeds fixture budget");
    // A public aligned render consumes an initial latency window and discards
    // its PCM before handing each requested partition to the plugin.
    const int prefix = plan.aligned ? static_cast<int>(latency) : 0;
    const int end = prefix + plan.frames;
    std::vector<float> result;
    result.reserve(plan.frames);
    std::vector<float> input_left(plan.max_block), input_right(plan.max_block);
    std::vector<float> output_left(plan.max_block), output_right(plan.max_block);

    float* input_channels[]{ input_left.data(), input_right.data() };
    float* output_channels[]{ output_left.data(), output_right.data() };
    AudioBusBuffers input;
    AudioBusBuffers output;
    input.numChannels = output.numChannels = 2;
    input.channelBuffers32 = input_channels;
    output.channelBuffers32 = output_channels;

    int absolute = 0;
    std::size_t call = 0;
    while (absolute < end) {
        const int samples = absolute < prefix ? std::min(plan.max_block, prefix - absolute)
            : std::min(plan.partition[call++ % plan.partition.size()], end - absolute);
        for (int i = 0; i < samples; ++i) {
            const float signal = float((absolute + i) % 59 - 29) / 512.0f;
            input_left[i] = signal;
            input_right[i] = signal;
        }
        ParameterChanges changes(1);
        int32 lane = 0, point = 0;
        auto queue = changes.addParameterData(gain, lane);
        check(queue != nullptr, "Gain queue");
        if (terminal_only) {
            check(queue->addPoint(0, gain_at(absolute + samples - 1), point) == kResultOk,
                  "terminal Gain point");
        } else {
            for (int local = 0; local < samples; ++local)
                check(queue->addPoint(local, gain_at(absolute + local), point) == kResultOk,
                      "Gain point");
        }
        ProcessData block;
        block.processMode = plan.process_mode;
        block.symbolicSampleSize = kSample32;
        block.numSamples = samples;
        block.numInputs = block.numOutputs = 1;
        block.inputs = &input;
        block.outputs = &output;
        block.inputParameterChanges = &changes;
        output.silenceFlags = 0;
        check(processor->process(block) == kResultOk, "process");
        check(std::equal(output_left.begin(), output_left.begin() + samples, output_right.begin()),
              "stereo result differs");
        if (absolute >= prefix)
            result.insert(result.end(), output_left.begin(), output_left.begin() + samples);
        absolute += samples;
    }
    std::printf("latency=%u gain_id=%u finished_samples=%zu\n",
                latency, gain, result.size());
    check(std::all_of(result.begin(), result.end(), [](float x) { return std::isfinite(x); }),
          "invalid output");
    check(std::any_of(result.begin() + Block, result.end(), [](float x) { return std::abs(x) > 1e-4f; }),
          "silent output");
    processor->setProcessing(false);
    check(component->setActive(false) == kResultOk, "deactivate");
    check(absolute == end && result.size() == static_cast<std::size_t>(plan.frames), "incomplete run");
    return { std::move(result), static_cast<int>(latency) };
}

static int compare(const char* label, const std::vector<float>& a, const std::vector<float>& b) {
    check(a.size() == b.size(), "different frame count");
    int different = 0;
    float worst = 0.0f;
    for (std::size_t i = 0; i < a.size(); ++i) {
        different += a[i] != b[i];
        worst = std::max(worst, std::abs(a[i] - b[i]));
    }
    std::printf("%s different=%d peak_delta=%.9g\n", label, different, double(worst));
    return different;
}

static void write_pcm(const char* name, const std::vector<float>& pcm) {
    std::ofstream out(name, std::ios::binary);
    out.write(reinterpret_cast<const char*>(pcm.data()), pcm.size() * sizeof(float));
    check(bool(out), "write reference PCM");
}

static void write_latency(const char* name, int latency) {
    std::ofstream out(name);
    out << latency << '\n';
    check(bool(out), "write reference latency");
}

static void render_realtime(const std::string& path, bool aligned) {
    const RenderPlan fixed_plan{{Block}, Block, Frames, kRealtime, aligned};
    const RenderPlan varied_plan{{17, 31, 16}, Block, Frames, kRealtime, aligned};
    const auto fixed = render(path, fixed_plan, false);
    const auto varied = render(path, varied_plan, false);
    const auto fixed_terminal = render(path, fixed_plan, true);
    const auto varied_terminal = render(path, varied_plan, true);
    check(fixed.latency == varied.latency, "partition changed reference latency");
    compare("dense variants", fixed.pcm, varied.pcm);
    check(compare("fixed dense/terminal", fixed.pcm, fixed_terminal.pcm) > 0, "fixed gain is insensitive");
    check(compare("varied dense/terminal", varied.pcm, varied_terminal.pcm) > 0, "varied gain is insensitive");
    write_pcm(aligned ? "aligned-fixed.f32le" : "fixed.f32le", fixed.pcm);
    write_pcm(aligned ? "aligned-varied.f32le" : "varied.f32le", varied.pcm);
    if (aligned)
        write_latency("latency.txt", fixed.latency);
}

static void controller_reference(const std::string& path) {
    std::string error;
    const auto module = VST3::Hosting::Module::create(path, error);
    if (!module)
        throw std::runtime_error(error);
    const auto& factory = module->getFactory();
    const auto classes = factory.classInfos();
    const auto info = std::find_if(classes.begin(), classes.end(), [](const auto& candidate) {
        return candidate.category() == kVstAudioEffectClass;
    });
    check(info != classes.end(), "plugin class");
    auto provider = owned(new PlugProvider(factory, *info, true));
    OPtr<IComponent> component = provider->getComponent();
    check(component != nullptr, "component");
    OPtr<IEditController> controller = provider->getController();
    check(controller != nullptr, "controller");
    std::ofstream out("controller.tsv");
    out << std::setprecision(std::numeric_limits<ParamValue>::max_digits10);
    auto write_value = [&](const char* name, const ParameterInfo& info, ParamValue normalized) {
        String128 display{};
        check(controller->getParamStringByValue(info.id, normalized, display) == kResultOk,
              "parameter display");
        const auto terminator = std::find(std::begin(display), std::end(display), 0);
        check(terminator != std::begin(display) && terminator != std::end(display),
              "non-empty terminated UTF-16 display");
        const auto plain = controller->normalizedParamToPlain(info.id, normalized);
        check(std::isfinite(normalized) && std::isfinite(plain), "finite controller values");
        out << name << '\t' << info.id << '\t' << info.stepCount << '\t'
            << normalized << '\t' << plain << '\t';
        for (auto unit = std::begin(display); unit != terminator; ++unit)
            out << std::hex << static_cast<std::uint16_t>(*unit) << ' ';
        out << std::dec << '\n';
    };
    bool gain = false, oversampling = false;
    for (int32 i = 0; i < controller->getParameterCount(); ++i) {
        ParameterInfo p{};
        check(controller->getParameterInfo(i, p) == kResultOk, "parameter info");
        const std::u16string title(p.title);
        if (title == u"Output Gain") {
            check(!gain && p.stepCount == 0, "continuous Output Gain");
            write_value("gain-default", p, controller->getParamNormalized(p.id));
            write_value("gain-changed", p, 0.625);
            gain = true;
        } else if (title == u"Oversampling") {
            check(!oversampling && p.stepCount > 0, "stepped Oversampling");
            write_value("oversampling-default", p, controller->getParamNormalized(p.id));
            write_value("oversampling-1x", p, 0.0);
            oversampling = true;
        }
    }
    check(gain && oversampling && bool(out), "written controller reference");
}

int main(int argc, char** argv) try {
    const bool aligned = argc == 3 && std::string(argv[2]) == "--aligned";
    const bool offline = argc == 6 && std::string(argv[2]) == "--offline";
    const bool controller = argc == 3 && std::string(argv[2]) == "--controller";
    check(argc == 2 || aligned || offline || controller,
          "usage: dense-automation BUNDLE [--aligned | --offline MAX_BLOCK BLOCK FRAMES | --controller]");
    auto context = owned(new HostApplication);
    PluginContextFactory::instance().setPluginContext(context.get());
    if (controller) {
        controller_reference(argv[1]);
    } else if (offline) {
        const int max_block = std::stoi(argv[3]);
        const int block = std::stoi(argv[4]);
        const int frames = std::stoi(argv[5]);
        check(0 < block && block <= max_block && max_block <= 65536, "invalid block size");
        check(64 < frames && frames <= 48000, "invalid frame count");
        const RenderPlan plan{{block}, max_block, frames, kOffline, true};
        const auto dense = render(argv[1], plan, false);
        const auto terminal = render(argv[1], plan, true);
        check(dense.latency == terminal.latency, "automation changed reference latency");
        check(compare("offline dense/terminal", dense.pcm, terminal.pcm) > 0, "offline gain is insensitive");
        write_pcm("offline.f32le", dense.pcm);
        write_latency("offline-latency.txt", dense.latency);
    } else {
        render_realtime(argv[1], aligned);
    }
    PluginContextFactory::instance().setPluginContext(nullptr);
    return 0;
} catch (const std::exception& error) {
    std::fprintf(stderr, "%s\n", error.what());
    return 1;
}
