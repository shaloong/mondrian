// Owned native CLAP probe for UMP Group routing and independent release.
#include <clap/clap.h>

#include <cstring>
#include <new>

static const char *const note_effect[] = {CLAP_PLUGIN_FEATURE_NOTE_EFFECT, nullptr};
static const char *const instrument[] = {CLAP_PLUGIN_FEATURE_INSTRUMENT, nullptr};
static const clap_plugin_descriptor_t source = {
    CLAP_VERSION, "org.mondrian.lab.ump-group-source", "Mondrian UMP Group Source",
    "Mondrian Lab", "", "", "", "0.1", "Two overlapping group addresses", note_effect
};
static const clap_plugin_descriptor_t sink = {
    CLAP_VERSION, "org.mondrian.lab.ump-group-sink", "Mondrian UMP Group Sink",
    "Mondrian Lab", "", "", "", "0.1", "Distinct PCM levels for the two groups", instrument
};
struct State { uint64_t sample = 0; uint8_t voices = 0; uint8_t pressured = 0; uint8_t controls = 0; };
static State &state(const clap_plugin_t *p) { return *static_cast<State *>(p->plugin_data); }
static bool CLAP_ABI ok(const clap_plugin_t *) { return true; }
static bool CLAP_ABI activate(const clap_plugin_t *, double, uint32_t, uint32_t) { return true; }
static void CLAP_ABI noop(const clap_plugin_t *) {}
static void CLAP_ABI reset(const clap_plugin_t *p) { state(p) = {}; }
static void CLAP_ABI destroy(const clap_plugin_t *p) { delete &state(p); delete p; }

static clap_process_status CLAP_ABI produce(const clap_plugin_t *p, const clap_process_t *op) {
    struct Edge { uint32_t sample; uint32_t word; uint32_t value; };
    static constexpr Edge edges[] = {
        {31, 0x42943c00, 0x80000000u}, {39, 0x4b943c03, 0x80007943u},
        {47, 0x2bb40764, 0u}, {48, 0x4bb40700, 0xc9249249u},
        {50, 0x42a43c00, 0x81234567u},
        {54, 0x42e40000, 0x80000000u}, {58, 0x4bd40000, 0xa0820820u},
        {61, 0x4bc40001, 0x05000100u},
        {67, 0x4b843c00, 0x80000000u}, {101, 0x42843c00, 0x80000000u}
    };
    auto &sample = state(p).sample;
    const auto end = sample + op->frames_count;
    for (auto edge : edges) {
        if (edge.sample < sample || edge.sample >= end) continue;
        const auto offset = static_cast<uint32_t>(edge.sample - sample);
        const clap_event_midi2_t event = {
            {sizeof(clap_event_midi2_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI2, 0},
            0, {edge.word, edge.value, 0, 0}
        };
        if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
    }
    sample = end;
    return CLAP_PROCESS_CONTINUE;
}

static bool apply_edge(State &s, const clap_event_header_t *header, uint32_t sample) {
    if (!header || header->space_id != CLAP_CORE_EVENT_SPACE_ID
        || header->type != CLAP_EVENT_MIDI2 || header->size != sizeof(clap_event_midi2_t)
        || header->time != sample) return false;
    const auto *event = reinterpret_cast<const clap_event_midi2_t *>(header);
    const uint32_t word = event->data[0];
    const uint32_t group = (word >> 24) & 15;
    const bool on = (word & 0x00f00000) == 0x00900000;
    const uint8_t voice = group == 2 ? 1 : group == 11 ? 2 : 0;
    if ((word & 0x00f00000) >= 0x00b00000) {
        if (!voice || !(s.voices & voice) || event->port_index != 0) return false;
        const auto data = event->data[1];
        if (word == 0x2bb40764 && data == 0) s.controls |= voice;
        else if (word == 0x4bb40700 && data == 0xc9249249u) s.controls &= static_cast<uint8_t>(~voice);
        else if (word == 0x42e40000 && data == 0x80000000u) s.controls |= voice;
        else if (word == 0x4bd40000 && data == 0xa0820820u) s.controls |= voice;
        else if (word == 0x4bc40001 && data == 0x05000100u) s.controls &= static_cast<uint8_t>(~voice);
        else return false;
        return true;
    }
    if ((word & 0x00f00000) == 0x00a00000) {
        if (word != 0x42a43c00 || event->data[1] != 0x81234567u
            || event->port_index != 0 || !(s.voices & voice)) return false;
        s.pressured |= voice;
        return true;
    }
    const bool pitched = group == 11 && on;
    const uint32_t expected = 0x40043c00 | (group << 24) | (on ? 0x900000 : 0x800000) | (pitched ? 3 : 0);
    const uint32_t payload = pitched ? 0x80007943u : 0x80000000u;
    if (word != expected || event->data[1] != payload || !voice || event->port_index != 0
        || (s.voices & voice) == (on ? voice : 0))
        return false;
    s.voices ^= voice;
    s.pressured &= static_cast<uint8_t>(~voice);
    s.controls &= static_cast<uint8_t>(~voice);
    return true;
}

static clap_process_status CLAP_ABI consume(const clap_plugin_t *p, const clap_process_t *op) {
    auto &s = state(p);
    if (op->audio_outputs_count != 1 || op->audio_outputs[0].channel_count != 2)
        return CLAP_PROCESS_ERROR;
    const auto *events = op->in_events;
    const auto count = events->size(events);
    uint32_t index = 0;
    for (uint32_t frame = 0; frame < op->frames_count; ++frame) {
        while (index < count) {
            const auto *event = events->get(events, index);
            if (event && event->time > frame) break;
            if (!apply_edge(s, event, frame)) return CLAP_PROCESS_ERROR;
            ++index;
        }
        const auto level = s.voices + ((s.pressured & 1) ? 3 : 0) + ((s.controls & 1) ? 1 : 0)
            + ((s.controls & 2) ? 1 : 0);
        for (uint32_t channel = 0; channel < 2; ++channel)
            op->audio_outputs[0].data32[channel][frame] = level / 8.0f;
    }
    return index == count ? CLAP_PROCESS_CONTINUE : CLAP_PROCESS_ERROR;
}

static uint32_t CLAP_ABI note_count(const clap_plugin_t *p, bool input) {
    return (p->desc == &sink) == input ? 1 : 0;
}
static bool CLAP_ABI note_info(const clap_plugin_t *p, uint32_t index, bool input, clap_note_port_info_t *info) {
    if (index != 0 || note_count(p, input) != 1) return false;
    *info = {};
    info->supported_dialects = info->preferred_dialect = CLAP_NOTE_DIALECT_MIDI2;
    std::memcpy(info->name, "UMP", sizeof("UMP"));
    return true;
}
static uint32_t CLAP_ABI audio_count(const clap_plugin_t *p, bool input) {
    return p->desc == &sink && !input ? 1 : 0;
}
static bool CLAP_ABI audio_info(const clap_plugin_t *p, uint32_t index, bool input, clap_audio_port_info_t *info) {
    if (index != 0 || audio_count(p, input) != 1) return false;
    *info = {};
    info->flags = CLAP_AUDIO_PORT_IS_MAIN;
    info->channel_count = 2;
    info->port_type = CLAP_PORT_STEREO;
    info->in_place_pair = CLAP_INVALID_ID;
    std::memcpy(info->name, "Stereo", sizeof("Stereo"));
    return true;
}
static const clap_plugin_note_ports_t notes = {note_count, note_info};
static const clap_plugin_audio_ports_t audio = {audio_count, audio_info};
static const void *CLAP_ABI extension(const clap_plugin_t *, const char *id) {
    if (std::strcmp(id, CLAP_EXT_NOTE_PORTS) == 0) return &notes;
    if (std::strcmp(id, CLAP_EXT_AUDIO_PORTS) == 0) return &audio;
    return nullptr;
}
static uint32_t CLAP_ABI count(const clap_plugin_factory_t *) { return 2; }
static const clap_plugin_descriptor_t *CLAP_ABI describe(const clap_plugin_factory_t *, uint32_t index) {
    const clap_plugin_descriptor_t *descriptors[] = {&source, &sink};
    return index < 2 ? descriptors[index] : nullptr;
}
static const clap_plugin_t *CLAP_ABI create(const clap_plugin_factory_t *, const clap_host_t *host, const char *id) {
    if (!clap_version_is_compatible(host->clap_version)) return nullptr;
    const auto *desc = std::strcmp(id, source.id) == 0 ? &source
        : std::strcmp(id, sink.id) == 0 ? &sink : nullptr;
    if (!desc) return nullptr;
    auto *data = new (std::nothrow) State{};
    if (!data) return nullptr;
    auto *p = new (std::nothrow) clap_plugin_t{
        desc, data, ok, destroy, activate, noop, ok, noop, reset,
        desc == &source ? produce : consume, extension, noop
    };
    if (!p) delete data;
    return p;
}
static const clap_plugin_factory_t factory = {count, describe, create};
static bool CLAP_ABI entry_init(const char *) { return true; }
static void CLAP_ABI entry_deinit() {}
static const void *CLAP_ABI get_factory(const char *id) {
    return std::strcmp(id, CLAP_PLUGIN_FACTORY_ID) == 0 ? &factory : nullptr;
}
extern "C" CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    CLAP_VERSION, entry_init, entry_deinit, get_factory
};
