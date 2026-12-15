#define _CRT_SECURE_NO_WARNINGS

#include <clap/clap.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static char g_log_path[2048] = {0};

static void append_lifecycle_line(const char *line) {
    if (g_log_path[0] == '\0' || !line) {
        return;
    }
    FILE *f = fopen(g_log_path, "ab");
    if (!f) {
        return;
    }
    fputs(line, f);
    fputc('\n', f);
    fclose(f);
}

static const char *const FEATURES[] = {
    CLAP_PLUGIN_FEATURE_AUDIO_EFFECT,
    CLAP_PLUGIN_FEATURE_UTILITY,
    CLAP_PLUGIN_FEATURE_STEREO,
    NULL
};

static const clap_plugin_descriptor_t DESCRIPTOR = {
    .clap_version = CLAP_VERSION_INIT,
    .id = "broadsword.test.lifecycle-probe",
    .name = "Broadsword Lifecycle Probe",
    .vendor = "Broadsword",
    .url = "https://broadsword.local/lifecycle-probe",
    .manual_url = "",
    .support_url = "",
    .version = "1.2.11",
    .description = "Minimal C CLAP plugin verifying dlopen/LoadLibrary refcounting and 0.5x gain",
    .features = FEATURES
};

static uint32_t CLAP_ABI audio_ports_count(const clap_plugin_t *plugin, bool is_input) {
    (void)plugin;
    (void)is_input;
    return 1;
}

static bool CLAP_ABI audio_ports_get(
    const clap_plugin_t *plugin,
    uint32_t index,
    bool is_input,
    clap_audio_port_info_t *info
) {
    (void)plugin;
    if (index != 0 || !info) {
        return false;
    }
    memset(info, 0, sizeof(*info));
    info->id = is_input ? 1 : 2;
    snprintf(info->name, sizeof(info->name), "%s", is_input ? "Probe In" : "Probe Out");
    info->flags = CLAP_AUDIO_PORT_IS_MAIN;
    info->channel_count = 2;
    info->port_type = CLAP_PORT_STEREO;
    info->in_place_pair = CLAP_INVALID_ID;
    return true;
}

static const clap_plugin_audio_ports_t AUDIO_PORTS_EXT = {
    .count = audio_ports_count,
    .get = audio_ports_get
};

static bool CLAP_ABI plugin_init(const clap_plugin_t *plugin) {
    (void)plugin;
    return true;
}

static void CLAP_ABI plugin_destroy(const clap_plugin_t *plugin) {
    free((void *)plugin);
}

static bool CLAP_ABI plugin_activate(
    const clap_plugin_t *plugin,
    double sample_rate,
    uint32_t min_frames_count,
    uint32_t max_frames_count
) {
    (void)plugin;
    (void)sample_rate;
    (void)min_frames_count;
    (void)max_frames_count;
    return true;
}

static void CLAP_ABI plugin_deactivate(const clap_plugin_t *plugin) {
    (void)plugin;
}

static bool CLAP_ABI plugin_start_processing(const clap_plugin_t *plugin) {
    (void)plugin;
    return true;
}

static void CLAP_ABI plugin_stop_processing(const clap_plugin_t *plugin) {
    (void)plugin;
}

static void CLAP_ABI plugin_reset(const clap_plugin_t *plugin) {
    (void)plugin;
}

static clap_process_status CLAP_ABI plugin_process(
    const clap_plugin_t *plugin,
    const clap_process_t *process
) {
    (void)plugin;
    if (!process || process->audio_inputs_count < 1 || process->audio_outputs_count < 1) {
        return CLAP_PROCESS_ERROR;
    }
    const clap_audio_buffer_t *in_buf = &process->audio_inputs[0];
    clap_audio_buffer_t *out_buf = &process->audio_outputs[0];
    if (!in_buf->data32 || !out_buf->data32) {
        return CLAP_PROCESS_ERROR;
    }
    uint32_t channels = in_buf->channel_count < out_buf->channel_count
        ? in_buf->channel_count
        : out_buf->channel_count;
    uint32_t frames = process->frames_count;
    for (uint32_t ch = 0; ch < channels; ++ch) {
        for (uint32_t f = 0; f < frames; ++f) {
            out_buf->data32[ch][f] = in_buf->data32[ch][f] * 0.5f;
        }
    }
    out_buf->constant_mask = 0;
    return CLAP_PROCESS_CONTINUE;
}

static const void *CLAP_ABI plugin_get_extension(const clap_plugin_t *plugin, const char *id) {
    (void)plugin;
    if (id && strcmp(id, CLAP_EXT_AUDIO_PORTS) == 0) {
        return &AUDIO_PORTS_EXT;
    }
    return NULL;
}

static void CLAP_ABI plugin_on_main_thread(const clap_plugin_t *plugin) {
    (void)plugin;
}

static uint32_t CLAP_ABI factory_get_plugin_count(const clap_plugin_factory_t *factory) {
    (void)factory;
    return 1;
}

static const clap_plugin_descriptor_t *CLAP_ABI factory_get_plugin_descriptor(
    const clap_plugin_factory_t *factory,
    uint32_t index
) {
    (void)factory;
    return index == 0 ? &DESCRIPTOR : NULL;
}

static const clap_plugin_t *CLAP_ABI factory_create_plugin(
    const clap_plugin_factory_t *factory,
    const clap_host_t *host,
    const char *plugin_id
) {
    (void)factory;
    if (!host || !plugin_id || strcmp(plugin_id, DESCRIPTOR.id) != 0) {
        return NULL;
    }
    clap_plugin_t *plug = (clap_plugin_t *)calloc(1, sizeof(clap_plugin_t));
    if (!plug) {
        return NULL;
    }
    plug->desc = &DESCRIPTOR;
    plug->plugin_data = NULL;
    plug->init = plugin_init;
    plug->destroy = plugin_destroy;
    plug->activate = plugin_activate;
    plug->deactivate = plugin_deactivate;
    plug->start_processing = plugin_start_processing;
    plug->stop_processing = plugin_stop_processing;
    plug->reset = plugin_reset;
    plug->process = plugin_process;
    plug->get_extension = plugin_get_extension;
    plug->on_main_thread = plugin_on_main_thread;
    return plug;
}

static const clap_plugin_factory_t FACTORY = {
    .get_plugin_count = factory_get_plugin_count,
    .get_plugin_descriptor = factory_get_plugin_descriptor,
    .create_plugin = factory_create_plugin
};

static bool CLAP_ABI entry_init(const char *plugin_path) {
    if (plugin_path && plugin_path[0] != '\0') {
        int written = snprintf(g_log_path, sizeof(g_log_path), "%s.lifecycle", plugin_path);
        if (written < 0 || (size_t)written >= sizeof(g_log_path)) {
            g_log_path[0] = '\0';
        }
    }
    append_lifecycle_line("init");
    return true;
}

static void CLAP_ABI entry_deinit(void) {
    append_lifecycle_line("deinit");
}

static const void *CLAP_ABI entry_get_factory(const char *factory_id) {
    if (factory_id && strcmp(factory_id, CLAP_PLUGIN_FACTORY_ID) == 0) {
        return &FACTORY;
    }
    return NULL;
}

CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    .clap_version = CLAP_VERSION_INIT,
    .init = entry_init,
    .deinit = entry_deinit,
    .get_factory = entry_get_factory
};
