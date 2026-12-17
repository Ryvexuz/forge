/* Two tiny stereo CLAP effects for the DAW insert-chain tests, compiled from
 * source by tests/song.rs against the staged CLAP SDK headers. No third-party
 * binary is involved.
 *
 *   default            broadsword.test.daw-gain     param 1 "Gain" [0, 2]
 *   -DDAW_ONE_POLE     broadsword.test.daw-one-pole param 2 "Coefficient" [0, 1]
 *
 * Gain:     out = (float)((double)in * gain)
 * One-pole: y = y + a * (in - y) in float, per channel, state reset on activate.
 * Parameter values change at their event's sample offset. Both save their
 * parameter as state. */
#include <clap/clap.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef DAW_ONE_POLE
#define PLUGIN_ID "broadsword.test.daw-one-pole"
#define PLUGIN_NAME "DAW One-Pole"
#define PARAM_ID 2u
#define PARAM_NAME "Coefficient"
#define PARAM_MAX 1.0
#define PARAM_DEFAULT 0.5
#define STATE_MAGIC 0x44415731u
#else
#define PLUGIN_ID "broadsword.test.daw-gain"
#define PLUGIN_NAME "DAW Gain"
#define PARAM_ID 1u
#define PARAM_NAME "Gain"
#define PARAM_MAX 2.0
#define PARAM_DEFAULT 1.0
#define STATE_MAGIC 0x44415730u
#endif

typedef struct {
    double value;
    float y[2];
} insert_t;

typedef struct {
    uint32_t magic;
    double value;
} saved_t;

static const char *const FEATURES[] = {CLAP_PLUGIN_FEATURE_AUDIO_EFFECT, CLAP_PLUGIN_FEATURE_STEREO, NULL};

static const clap_plugin_descriptor_t DESCRIPTOR = {
    .clap_version = CLAP_VERSION_INIT,
    .id = PLUGIN_ID,
    .name = PLUGIN_NAME,
    .vendor = "Broadsword",
    .url = "",
    .manual_url = "",
    .support_url = "",
    .version = "1.0.0",
    .description = "DAW insert-chain test effect",
    .features = FEATURES,
};

static insert_t *self_of(const clap_plugin_t *plugin) { return (insert_t *)plugin->plugin_data; }

static uint32_t CLAP_ABI ports_count(const clap_plugin_t *plugin, bool is_input) {
    (void)plugin;
    (void)is_input;
    return 1;
}

static bool CLAP_ABI ports_get(const clap_plugin_t *plugin, uint32_t index, bool is_input,
                               clap_audio_port_info_t *info) {
    (void)plugin;
    if (index != 0 || !info) return false;
    memset(info, 0, sizeof(*info));
    info->id = is_input ? 1 : 2;
    snprintf(info->name, sizeof(info->name), "%s", is_input ? "In" : "Out");
    info->flags = CLAP_AUDIO_PORT_IS_MAIN;
    info->channel_count = 2;
    info->port_type = CLAP_PORT_STEREO;
    info->in_place_pair = CLAP_INVALID_ID;
    return true;
}

static const clap_plugin_audio_ports_t PORTS = {.count = ports_count, .get = ports_get};

static uint32_t CLAP_ABI params_count(const clap_plugin_t *plugin) {
    (void)plugin;
    return 1;
}

static bool CLAP_ABI params_info(const clap_plugin_t *plugin, uint32_t index, clap_param_info_t *info) {
    (void)plugin;
    if (index != 0 || !info) return false;
    memset(info, 0, sizeof(*info));
    info->id = PARAM_ID;
    info->flags = CLAP_PARAM_IS_AUTOMATABLE;
    snprintf(info->name, sizeof(info->name), "%s", PARAM_NAME);
    info->min_value = 0.0;
    info->max_value = PARAM_MAX;
    info->default_value = PARAM_DEFAULT;
    return true;
}

static bool CLAP_ABI params_value(const clap_plugin_t *plugin, clap_id id, double *out) {
    if (id != PARAM_ID || !out) return false;
    *out = self_of(plugin)->value;
    return true;
}

static bool CLAP_ABI params_to_text(const clap_plugin_t *plugin, clap_id id, double value, char *out,
                                    uint32_t size) {
    (void)plugin;
    if (id != PARAM_ID || !out || size == 0) return false;
    snprintf(out, size, "%.6f", value);
    return true;
}

static bool CLAP_ABI params_from_text(const clap_plugin_t *plugin, clap_id id, const char *text,
                                      double *out) {
    (void)plugin;
    if (id != PARAM_ID || !text || !out) return false;
    char *end = NULL;
    double v = strtod(text, &end);
    if (end == text) return false;
    *out = v;
    return true;
}

static void apply(insert_t *p, const clap_event_header_t *hdr) {
    if (!hdr || hdr->space_id != CLAP_CORE_EVENT_SPACE_ID || hdr->type != CLAP_EVENT_PARAM_VALUE) return;
    const clap_event_param_value_t *ev = (const clap_event_param_value_t *)hdr;
    if (ev->param_id == PARAM_ID && ev->value >= 0.0 && ev->value <= PARAM_MAX) p->value = ev->value;
}

static void CLAP_ABI params_flush(const clap_plugin_t *plugin, const clap_input_events_t *in,
                                  const clap_output_events_t *out) {
    (void)out;
    if (!in) return;
    for (uint32_t i = 0; i < in->size(in); ++i) apply(self_of(plugin), in->get(in, i));
}

static const clap_plugin_params_t PARAMS = {
    .count = params_count,
    .get_info = params_info,
    .get_value = params_value,
    .value_to_text = params_to_text,
    .text_to_value = params_from_text,
    .flush = params_flush,
};

static bool CLAP_ABI state_save(const clap_plugin_t *plugin, const clap_ostream_t *stream) {
    /* Zero the padding so saved state is byte-for-byte deterministic. */
    saved_t st;
    memset(&st, 0, sizeof(st));
    st.magic = STATE_MAGIC;
    st.value = self_of(plugin)->value;
    const uint8_t *bytes = (const uint8_t *)&st;
    size_t done = 0;
    while (done < sizeof(st)) {
        int64_t n = stream->write(stream, bytes + done, sizeof(st) - done);
        if (n <= 0) return false;
        done += (size_t)n;
    }
    return true;
}

static bool CLAP_ABI state_load(const clap_plugin_t *plugin, const clap_istream_t *stream) {
    saved_t st;
    uint8_t *bytes = (uint8_t *)&st;
    size_t done = 0;
    while (done < sizeof(st)) {
        int64_t n = stream->read(stream, bytes + done, sizeof(st) - done);
        if (n <= 0) return false;
        done += (size_t)n;
    }
    if (st.magic != STATE_MAGIC || !(st.value >= 0.0 && st.value <= PARAM_MAX)) return false;
    self_of(plugin)->value = st.value;
    return true;
}

static const clap_plugin_state_t STATE = {.save = state_save, .load = state_load};

static bool CLAP_ABI plugin_init(const clap_plugin_t *plugin) {
    (void)plugin;
    return true;
}

static void CLAP_ABI plugin_destroy(const clap_plugin_t *plugin) {
    free(plugin->plugin_data);
    free((void *)plugin);
}

static bool CLAP_ABI plugin_activate(const clap_plugin_t *plugin, double rate, uint32_t min_frames,
                                     uint32_t max_frames) {
    (void)rate;
    (void)min_frames;
    (void)max_frames;
    self_of(plugin)->y[0] = 0.0f;
    self_of(plugin)->y[1] = 0.0f;
    return true;
}

static void CLAP_ABI plugin_deactivate(const clap_plugin_t *plugin) { (void)plugin; }
static bool CLAP_ABI plugin_start(const clap_plugin_t *plugin) {
    (void)plugin;
    return true;
}
static void CLAP_ABI plugin_stop(const clap_plugin_t *plugin) { (void)plugin; }
static void CLAP_ABI plugin_reset(const clap_plugin_t *plugin) {
    self_of(plugin)->y[0] = 0.0f;
    self_of(plugin)->y[1] = 0.0f;
}

static clap_process_status CLAP_ABI plugin_process(const clap_plugin_t *plugin, const clap_process_t *pr) {
    if (pr->audio_inputs_count < 1 || pr->audio_outputs_count < 1) return CLAP_PROCESS_ERROR;
    insert_t *p = self_of(plugin);
    const clap_audio_buffer_t *in = &pr->audio_inputs[0];
    clap_audio_buffer_t *out = &pr->audio_outputs[0];
    if (!in->data32 || !out->data32 || in->channel_count != 2 || out->channel_count != 2) {
        return CLAP_PROCESS_ERROR;
    }
    uint32_t events = pr->in_events ? pr->in_events->size(pr->in_events) : 0;
    uint32_t next = 0;
    for (uint32_t f = 0; f < pr->frames_count; ++f) {
        while (next < events) {
            const clap_event_header_t *hdr = pr->in_events->get(pr->in_events, next);
            if (!hdr || hdr->time > f) break;
            apply(p, hdr);
            next++;
        }
        for (uint32_t ch = 0; ch < 2; ++ch) {
            float x = in->data32[ch][f];
#ifdef DAW_ONE_POLE
            float a = (float)p->value;
            p->y[ch] = p->y[ch] + a * (x - p->y[ch]);
            out->data32[ch][f] = p->y[ch];
#else
            out->data32[ch][f] = (float)((double)x * p->value);
#endif
        }
    }
    while (next < events) apply(p, pr->in_events->get(pr->in_events, next++));
    out->constant_mask = 0;
    return CLAP_PROCESS_CONTINUE;
}

static const void *CLAP_ABI plugin_extension(const clap_plugin_t *plugin, const char *id) {
    (void)plugin;
    if (!id) return NULL;
    if (strcmp(id, CLAP_EXT_AUDIO_PORTS) == 0) return &PORTS;
    if (strcmp(id, CLAP_EXT_PARAMS) == 0) return &PARAMS;
    if (strcmp(id, CLAP_EXT_STATE) == 0) return &STATE;
    return NULL;
}

static void CLAP_ABI plugin_main_thread(const clap_plugin_t *plugin) { (void)plugin; }

static uint32_t CLAP_ABI factory_count(const clap_plugin_factory_t *factory) {
    (void)factory;
    return 1;
}

static const clap_plugin_descriptor_t *CLAP_ABI factory_descriptor(const clap_plugin_factory_t *factory,
                                                                     uint32_t index) {
    (void)factory;
    return index == 0 ? &DESCRIPTOR : NULL;
}

static const clap_plugin_t *CLAP_ABI factory_create(const clap_plugin_factory_t *factory,
                                                    const clap_host_t *host, const char *id) {
    (void)factory;
    if (!host || !id || strcmp(id, DESCRIPTOR.id) != 0) return NULL;
    insert_t *data = calloc(1, sizeof(insert_t));
    clap_plugin_t *plug = calloc(1, sizeof(clap_plugin_t));
    if (!data || !plug) {
        free(data);
        free(plug);
        return NULL;
    }
    data->value = PARAM_DEFAULT;
    plug->desc = &DESCRIPTOR;
    plug->plugin_data = data;
    plug->init = plugin_init;
    plug->destroy = plugin_destroy;
    plug->activate = plugin_activate;
    plug->deactivate = plugin_deactivate;
    plug->start_processing = plugin_start;
    plug->stop_processing = plugin_stop;
    plug->reset = plugin_reset;
    plug->process = plugin_process;
    plug->get_extension = plugin_extension;
    plug->on_main_thread = plugin_main_thread;
    return plug;
}

static const clap_plugin_factory_t FACTORY = {
    .get_plugin_count = factory_count,
    .get_plugin_descriptor = factory_descriptor,
    .create_plugin = factory_create,
};

static bool CLAP_ABI entry_init(const char *path) {
    (void)path;
    return true;
}
static void CLAP_ABI entry_deinit(void) {}
static const void *CLAP_ABI entry_factory(const char *id) {
    return id && strcmp(id, CLAP_PLUGIN_FACTORY_ID) == 0 ? &FACTORY : NULL;
}

CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    .clap_version = CLAP_VERSION_INIT,
    .init = entry_init,
    .deinit = entry_deinit,
    .get_factory = entry_factory,
};
