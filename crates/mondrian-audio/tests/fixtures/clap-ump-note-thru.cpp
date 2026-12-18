// Owned MIDI 2.0 input/output fixture for the native audio and Export tests.
#include <clap/clap.h>

#include <cstring>
#include <new>

static const char *const features[] = {CLAP_PLUGIN_FEATURE_NOTE_EFFECT, nullptr};
static const clap_plugin_descriptor_t descriptor = {
    CLAP_VERSION, "org.mondrian.lab.ump-note-thru", "Mondrian UMP Note Thru",
    "Mondrian Lab", "", "", "", "0.1", "MIDI 2.0 note pass-through fixture", features
};

static bool CLAP_ABI plugin_init(const clap_plugin_t *) { return true; }
static void CLAP_ABI plugin_destroy(const clap_plugin_t *plugin) {
    delete plugin;
}
static bool CLAP_ABI activate(const clap_plugin_t *, double, uint32_t, uint32_t) {
    return true;
}
static void CLAP_ABI noop(const clap_plugin_t *) {}
static bool CLAP_ABI start(const clap_plugin_t *) { return true; }

static clap_process_status CLAP_ABI process(const clap_plugin_t *, const clap_process_t *op) {
    for (uint32_t i = 0, count = op->in_events->size(op->in_events); i < count; ++i) {
        const clap_event_header_t *header = op->in_events->get(op->in_events, i);
        if (!header || header->space_id != CLAP_CORE_EVENT_SPACE_ID || header->type != CLAP_EVENT_MIDI2)
            continue;
        if (header->size != sizeof(clap_event_midi2_t))
            return CLAP_PROCESS_ERROR;
        const auto *event = reinterpret_cast<const clap_event_midi2_t *>(header);
        const uint32_t message = event->data[0] >> 16;
        if ((message & 0xfff0) != 0x4090 && (message & 0xfff0) != 0x4080)
            continue;
        if (event->port_index != 0 || !op->out_events->try_push(op->out_events, header))
            return CLAP_PROCESS_ERROR;
    }
    return CLAP_PROCESS_CONTINUE;
}

static uint32_t CLAP_ABI port_count(const clap_plugin_t *, bool) { return 1; }
static bool CLAP_ABI port_info(const clap_plugin_t *, uint32_t index, bool is_input, clap_note_port_info_t *info) {
    if (index != 0) return false;
    *info = {};
    info->id = 0;
    info->supported_dialects = CLAP_NOTE_DIALECT_MIDI2;
    info->preferred_dialect = CLAP_NOTE_DIALECT_MIDI2;
    const char *name = is_input ? "UMP In" : "UMP Out";
    std::memcpy(info->name, name, std::strlen(name) + 1);
    return true;
}
static const clap_plugin_note_ports_t ports = {port_count, port_info};
static const void *CLAP_ABI extension(const clap_plugin_t *, const char *id) {
    return std::strcmp(id, CLAP_EXT_NOTE_PORTS) == 0 ? &ports : nullptr;
}

static uint32_t CLAP_ABI plugin_count(const clap_plugin_factory_t *) { return 1; }
static const clap_plugin_descriptor_t *CLAP_ABI plugin_descriptor(const clap_plugin_factory_t *, uint32_t index) {
    return index == 0 ? &descriptor : nullptr;
}
static const clap_plugin_t *CLAP_ABI create(
        const clap_plugin_factory_t *, const clap_host_t *host, const char *id) {
    if (std::strcmp(id, descriptor.id) != 0 || !clap_version_is_compatible(host->clap_version))
        return nullptr;
    return new (std::nothrow) clap_plugin_t{
        &descriptor, nullptr, plugin_init, plugin_destroy, activate, noop, start, noop, noop,
        process, extension, noop
    };
}
static const clap_plugin_factory_t factory = {plugin_count, plugin_descriptor, create};

static bool CLAP_ABI entry_init(const char *) { return true; }
static void CLAP_ABI entry_deinit() {}
static const void *CLAP_ABI get_factory(const char *id) {
    return std::strcmp(id, CLAP_PLUGIN_FACTORY_ID) == 0 ? &factory : nullptr;
}
extern "C" CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    CLAP_VERSION, entry_init, entry_deinit, get_factory
};
