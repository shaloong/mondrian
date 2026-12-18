// Owned CLAP event producer for the sustained tuning compatibility test.
#include <clap/clap.h>

#include <cstring>
#include <new>

#if defined(MONDRIAN_TEST_PRESSURE) || defined(MONDRIAN_TEST_CHOKE) || defined(MONDRIAN_TEST_CHANNEL_CC)
// Use block-start events for the published Surge XT's inner-block Note On.
static constexpr uint32_t note_on = 256, raise = 16'384, neutral = 32'256, note_off = 48'128;
#else
static constexpr uint32_t note_on = 31, raise = 16'131, neutral = 32'199, note_off = 48'137;
#endif
#ifdef MONDRIAN_TEST_PRESSURE
static constexpr bool pressure_probe = true;
#else
static constexpr bool pressure_probe = false;
#endif
#ifdef MONDRIAN_TEST_CHOKE
static constexpr bool choke_probe = true;
#else
static constexpr bool choke_probe = false;
#endif
#ifdef MONDRIAN_TEST_UMP_ONSET
static constexpr bool ump_onset_probe = true;
#else
static constexpr bool ump_onset_probe = false;
#endif
#ifdef MONDRIAN_TEST_MIDI1_PRESSURE
static constexpr bool midi1_pressure_probe = true;
#else
static constexpr bool midi1_pressure_probe = false;
#endif
#ifdef MONDRIAN_TEST_MIDI2_PRESSURE
static constexpr bool midi2_pressure_probe = true;
#else
static constexpr bool midi2_pressure_probe = false;
#endif
static_assert(!(midi1_pressure_probe && midi2_pressure_probe));
static_assert(!(midi1_pressure_probe || midi2_pressure_probe) || pressure_probe);
#ifdef MONDRIAN_TEST_CHANNEL_CC
static constexpr bool channel_cc_probe = true;
#else
static constexpr bool channel_cc_probe = false;
#endif
#ifdef MONDRIAN_TEST_CHANNEL_CC_UMP
static constexpr bool channel_cc_ump = true;
#else
static constexpr bool channel_cc_ump = false;
#endif
#ifdef MONDRIAN_TEST_CHANNEL_BEND
static constexpr bool channel_bend_probe = true;
#else
static constexpr bool channel_bend_probe = false;
#endif
static_assert(!channel_bend_probe || channel_cc_probe);
static const char *const features[] = {CLAP_PLUGIN_FEATURE_NOTE_EFFECT, nullptr};
static const clap_plugin_descriptor_t descriptor = {
    CLAP_VERSION, "org.mondrian.lab.sustained-tuning", "Mondrian Sustained Tuning",
    "Mondrian Lab", "", "", "", "0.1", "Timed native note-expression fixture", features
};

struct Clock { uint64_t sample = 0; };
static Clock &clock(const clap_plugin_t *plugin) { return *static_cast<Clock *>(plugin->plugin_data); }
static bool CLAP_ABI ok(const clap_plugin_t *) { return true; }
static bool CLAP_ABI activate(const clap_plugin_t *, double, uint32_t, uint32_t) { return true; }
static void CLAP_ABI noop(const clap_plugin_t *) {}
static void CLAP_ABI reset(const clap_plugin_t *plugin) { clock(plugin).sample = 0; }
static void CLAP_ABI destroy(const clap_plugin_t *plugin) {
    delete &clock(plugin);
    delete plugin;
}

static clap_process_status CLAP_ABI process(const clap_plugin_t *plugin, const clap_process_t *op) {
    auto &sample = clock(plugin).sample;
    const auto end = sample + op->frames_count;
    const uint32_t times[] = {note_on, raise, neutral, note_off};
    for (const auto at : times) {
        if (at < sample || at >= end) continue;
        const auto offset = static_cast<uint32_t>(at - sample);
        if constexpr (channel_cc_probe) {
            if (at == raise || at == neutral) {
                if constexpr (channel_cc_ump) {
                    const clap_event_midi2_t event = {
                        {sizeof(clap_event_midi2_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI2, 0},
                        0, {channel_bend_probe ? 0x40e00000u : 0x40b00100u,
                            at == raise ? 0xffffffffu : channel_bend_probe ? 0x80000000u : 0u, 0, 0}
                    };
                    if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
                } else {
                    const clap_event_midi_t event = {
                        {sizeof(clap_event_midi_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, 0},
                        0, {static_cast<uint8_t>(channel_bend_probe ? 0xe0 : 0xb0),
                            static_cast<uint8_t>(channel_bend_probe ? (at == raise ? 127 : 0) : 1),
                            static_cast<uint8_t>(at == raise ? 127 : channel_bend_probe ? 64 : 0)}
                    };
                    if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
                }
                continue;
            }
        }
        if constexpr (midi1_pressure_probe || midi2_pressure_probe) {
            const bool expression = at == raise || at == neutral;
            const uint8_t status = expression ? 0xa0 : at == note_on ? 0x90 : 0x80;
            const uint8_t keys[] = {60, 69};
            for (const auto key : keys) {
                if (expression && key != 60) continue;
                if constexpr (midi1_pressure_probe) {
                    const uint8_t value = expression ? (at == raise ? 127 : 0) : at == note_on ? 96 : 32;
                    const clap_event_midi_t event = {
                        {sizeof(clap_event_midi_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, 0},
                        0, {status, key, value}
                    };
                    if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
                } else {
                    const uint32_t value = expression ? (at == raise ? 0xffffffffu : 0u)
                        : at == note_on ? 0xc0000000u : 0x40000000u;
                    const clap_event_midi2_t event = {
                        {sizeof(clap_event_midi2_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI2, 0},
                        0, {0x40000000u | (uint32_t(status) << 16) | (uint32_t(key) << 8), value, 0, 0}
                    };
                    if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
                }
            }
            continue;
        }
        if constexpr (choke_probe) {
            if (at != note_on) {
                const bool exact = at == raise;
                const clap_event_note_t stop = {
                    {sizeof(clap_event_note_t), offset, CLAP_CORE_EVENT_SPACE_ID,
                     static_cast<uint16_t>(at == note_off ? CLAP_EVENT_NOTE_OFF : CLAP_EVENT_NOTE_CHOKE), 0},
                    exact ? 73 : -1, static_cast<int16_t>(exact ? 0 : -1),
                    static_cast<int16_t>(exact ? 0 : -1), static_cast<int16_t>(exact ? 60 : -1), 0.0
                };
                if (!op->out_events->try_push(op->out_events, &stop.header)) return CLAP_PROCESS_ERROR;
                continue;
            }
        }
        if constexpr (ump_onset_probe) {
            if (at == raise || at == neutral) {
                const clap_event_note_expression_t expression = {
                    {sizeof(clap_event_note_expression_t), offset, CLAP_CORE_EVENT_SPACE_ID,
                     CLAP_EVENT_NOTE_EXPRESSION, 0},
                    CLAP_NOTE_EXPRESSION_TUNING, -1, 0, 0, 60, at == raise ? 1.0 : 0.0
                };
                if (!op->out_events->try_push(op->out_events, &expression.header)) return CLAP_PROCESS_ERROR;
                continue;
            }
            const clap_event_midi2_t event = {
                {sizeof(clap_event_midi2_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI2, 0},
                0, {at == note_on ? 0x40903c03u : 0x40803c00u,
                    at == note_on ? 0xc0007943u : 0x40000000u, 0, 0}
            };
            if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
            continue;
        }
        if (at == note_on && !pressure_probe && !choke_probe && !channel_cc_probe) {
            const clap_event_note_expression_t onset = {
                {sizeof(clap_event_note_expression_t), offset, CLAP_CORE_EVENT_SPACE_ID,
                 CLAP_EVENT_NOTE_EXPRESSION, 0},
                CLAP_NOTE_EXPRESSION_TUNING, 73, 0, 0, 60, 0.5
            };
            if (!op->out_events->try_push(op->out_events, &onset.header)) return CLAP_PROCESS_ERROR;
        }
#ifdef MONDRIAN_TEST_WILDCARD_RELEASE
        // Both keys were started with distinct IDs in an earlier block.
        if (at == note_off) {
            const clap_event_note_t release = {
                {sizeof(clap_event_note_t), offset, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_NOTE_OFF, 0},
                -1, -1, 0, -1, 0.25
            };
            if (!op->out_events->try_push(op->out_events, &release.header)) return CLAP_PROCESS_ERROR;
            continue;
        }
#endif
        if (at == note_on || at == note_off) {
            const int16_t keys[] = {60, 69};
            for (const auto key : keys) {
                const clap_event_note_t event = {
                    {sizeof(clap_event_note_t), offset, CLAP_CORE_EVENT_SPACE_ID,
                     static_cast<uint16_t>(at == note_on ? CLAP_EVENT_NOTE_ON : CLAP_EVENT_NOTE_OFF), 0},
                    key + 13, 0, 0, key, at == note_on ? 0.75 : 0.25
                };
                if (!op->out_events->try_push(op->out_events, &event.header)) return CLAP_PROCESS_ERROR;
            }
        } else {
            const clap_event_note_expression_t broad = {
                {sizeof(clap_event_note_expression_t), offset, CLAP_CORE_EVENT_SPACE_ID,
                 CLAP_EVENT_NOTE_EXPRESSION, 0},
                pressure_probe ? CLAP_NOTE_EXPRESSION_PRESSURE : CLAP_NOTE_EXPRESSION_TUNING,
                -1, -1, -1, -1, !pressure_probe && at == raise ? 1.0 : 0.0
            };
            if (!op->out_events->try_push(op->out_events, &broad.header)) return CLAP_PROCESS_ERROR;
            if (at == raise) {
                auto exact = broad;
                exact.note_id = 73;
                exact.port_index = 0;
                exact.channel = 0;
                exact.key = 60;
                exact.value = pressure_probe ? 1.0 : 3.0;
                if (!op->out_events->try_push(op->out_events, &exact.header)) return CLAP_PROCESS_ERROR;
            }
        }
    }
    sample = end;
    return CLAP_PROCESS_CONTINUE;
}

static uint32_t CLAP_ABI port_count(const clap_plugin_t *, bool input) { return input ? 0 : 1; }
static bool CLAP_ABI port_info(const clap_plugin_t *, uint32_t index, bool input, clap_note_port_info_t *info) {
    if (input || index != 0) return false;
    *info = {};
    if constexpr (midi1_pressure_probe) {
        info->preferred_dialect = info->supported_dialects = CLAP_NOTE_DIALECT_MIDI;
    } else if constexpr (midi2_pressure_probe) {
        info->preferred_dialect = info->supported_dialects = CLAP_NOTE_DIALECT_MIDI2;
    } else {
        info->preferred_dialect = ump_onset_probe ? CLAP_NOTE_DIALECT_MIDI2 : CLAP_NOTE_DIALECT_CLAP;
        info->supported_dialects = ump_onset_probe ? CLAP_NOTE_DIALECT_MIDI2 | CLAP_NOTE_DIALECT_CLAP : CLAP_NOTE_DIALECT_CLAP;
        if constexpr (channel_cc_probe) {
            info->supported_dialects |= channel_cc_ump ? CLAP_NOTE_DIALECT_MIDI2 : CLAP_NOTE_DIALECT_MIDI;
        }
    }
    std::memcpy(info->name, "Note Out", sizeof("Note Out"));
    return true;
}

static const clap_plugin_note_ports_t note_ports = {port_count, port_info};
static const void *CLAP_ABI extension(const clap_plugin_t *, const char *id) {
    return std::strcmp(id, CLAP_EXT_NOTE_PORTS) == 0 ? &note_ports : nullptr;
}
static uint32_t CLAP_ABI count(const clap_plugin_factory_t *) { return 1; }
static const clap_plugin_descriptor_t *CLAP_ABI describe(const clap_plugin_factory_t *, uint32_t index) {
    return index == 0 ? &descriptor : nullptr;
}
static const clap_plugin_t *CLAP_ABI create(const clap_plugin_factory_t *, const clap_host_t *host, const char *id) {
    if (!clap_version_is_compatible(host->clap_version) || std::strcmp(id, descriptor.id) != 0) return nullptr;
    auto *state = new (std::nothrow) Clock{};
    if (!state) return nullptr;
    auto *plugin = new (std::nothrow) clap_plugin_t{
        &descriptor, state, ok, destroy, activate, noop, ok, noop, reset, process, extension, noop
    };
    if (!plugin) delete state;
    return plugin;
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
