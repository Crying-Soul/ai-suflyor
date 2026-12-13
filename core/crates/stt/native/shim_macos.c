// Runtime loader for the app-bundled libwhisper.dylib on macOS. Keeping this
// small shim means Rust does not need to mirror whisper.cpp structs passed by
// value, and lets the Electron package supply a relocatable Metal build.
#include "whisper.h"
#include <dlfcn.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

typedef struct whisper_context *(*p_init_from_file_with_params)(const char *, struct whisper_context_params);
typedef struct whisper_context_params (*p_context_default_params)(void);
typedef struct whisper_state *(*p_init_state)(struct whisper_context *);
typedef struct whisper_full_params (*p_full_default_params)(enum whisper_sampling_strategy);
typedef int (*p_full_with_state)(struct whisper_context *, struct whisper_state *, struct whisper_full_params,
                                 const float *, int);
typedef int (*p_n_segments)(struct whisper_state *);
typedef const char *(*p_segment_text)(struct whisper_state *, int);
typedef float (*p_no_speech)(struct whisper_state *, int);
typedef int (*p_n_tokens)(struct whisper_state *, int);
typedef whisper_token_data (*p_token_data)(struct whisper_state *, int, int);
typedef whisper_token (*p_token_ctx)(struct whisper_context *);
typedef int (*p_lang_id)(struct whisper_state *);
typedef const char *(*p_lang_str)(int);
typedef void (*p_free_state)(struct whisper_state *);
typedef void (*p_free)(struct whisper_context *);
typedef const char *(*p_sysinfo)(void);
typedef void (*p_log_set)(ggml_log_callback, void *);

static struct {
    p_init_from_file_with_params init_from_file_with_params;
    p_context_default_params context_default_params;
    p_init_state init_state;
    p_full_default_params full_default_params;
    p_full_with_state full_with_state;
    p_n_segments n_segments;
    p_segment_text segment_text;
    p_no_speech no_speech;
    p_n_tokens n_tokens;
    p_token_data token_data;
    p_token_ctx token_eot;
    p_lang_id lang_id;
    p_lang_str lang_str;
    p_free_state free_state;
    p_free free_ctx;
    p_sysinfo sysinfo;
    p_log_set log_set;
} W;

static int g_loaded = 0;
static int g_verbose = 0;

static void quiet_log(enum ggml_log_level level, const char *text, void *user) {
    (void)user;
    if (g_verbose || level >= GGML_LOG_LEVEL_WARN)
        fputs(text, stderr);
}

#define LOAD(field, name)                                                                                              \
    do {                                                                                                               \
        *(void **)(&W.field) = dlsym(h, name);                                                                         \
        if (!W.field) {                                                                                                \
            snprintf(err, errlen, "symbol %s not found: %s", name, dlerror());                                         \
            return -2;                                                                                                 \
        }                                                                                                              \
    } while (0)

int ws_load(const char *dylib_path, const char *unused_gpu_backend, int verbose, char *err, int errlen) {
    (void)unused_gpu_backend;
    if (g_loaded)
        return 0;
    g_verbose = verbose;
    void *h = dlopen(dylib_path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        snprintf(err, errlen, "dlopen failed: %s", dlerror());
        return -1;
    }
    LOAD(init_from_file_with_params, "whisper_init_from_file_with_params");
    LOAD(context_default_params, "whisper_context_default_params");
    LOAD(init_state, "whisper_init_state");
    LOAD(full_default_params, "whisper_full_default_params");
    LOAD(full_with_state, "whisper_full_with_state");
    LOAD(n_segments, "whisper_full_n_segments_from_state");
    LOAD(segment_text, "whisper_full_get_segment_text_from_state");
    LOAD(no_speech, "whisper_full_get_segment_no_speech_prob_from_state");
    LOAD(n_tokens, "whisper_full_n_tokens_from_state");
    LOAD(token_data, "whisper_full_get_token_data_from_state");
    LOAD(token_eot, "whisper_token_eot");
    LOAD(lang_id, "whisper_full_lang_id_from_state");
    LOAD(lang_str, "whisper_lang_str");
    LOAD(free_state, "whisper_free_state");
    LOAD(free_ctx, "whisper_free");
    LOAD(sysinfo, "whisper_print_system_info");
    LOAD(log_set, "whisper_log_set");
    W.log_set(quiet_log, NULL);
    g_loaded = 1;
    return 0;
}

const char *ws_system_info(void) {
    return g_loaded ? W.sysinfo() : "";
}
void *ws_init(const char *model, int gpu, int device, int flash) {
    if (!g_loaded)
        return NULL;
    struct whisper_context_params params = W.context_default_params();
    params.use_gpu = gpu != 0;
    params.gpu_device = device;
    params.flash_attn = flash != 0;
    return W.init_from_file_with_params(model, params);
}
void *ws_state_new(void *ctx) {
    return W.init_state((struct whisper_context *)ctx);
}
void ws_state_free(void *state) {
    W.free_state((struct whisper_state *)state);
}
void ws_free(void *ctx) {
    W.free_ctx((struct whisper_context *)ctx);
}

typedef struct {
    const char *language;
    const char *initial_prompt;
    int n_threads;
    int beam_size;
    int single_segment;
    int no_timestamps;
    float temperature_inc;
    float no_speech_thold;
    int audio_ctx;
    volatile const int *abort_flag;
    unsigned int timeout_ms;
} ws_opts;
typedef struct {
    volatile const int *flag;
    uint64_t deadline_ms;
} abort_ctx;
static uint64_t monotonic_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}
static bool abort_cb(void *user) {
    const abort_ctx *a = user;
    return (a->flag && *a->flag != 0) || (a->deadline_ms && monotonic_ms() > a->deadline_ms);
}

#define WS_TIMED_OUT -1000
int ws_full(void *ctx, void *state, const float *samples, int n, const ws_opts *o) {
    struct whisper_full_params p =
        W.full_default_params(o->beam_size > 1 ? WHISPER_SAMPLING_BEAM_SEARCH : WHISPER_SAMPLING_GREEDY);
    p.n_threads = o->n_threads;
    p.translate = false;
    p.no_context = true;
    p.no_timestamps = o->no_timestamps != 0;
    p.single_segment = o->single_segment != 0;
    p.print_special = false;
    p.print_progress = false;
    p.print_realtime = false;
    p.print_timestamps = false;
    p.suppress_blank = true;
    p.suppress_nst = true;
    p.temperature = 0.0f;
    p.temperature_inc = o->temperature_inc;
    p.no_speech_thold = o->no_speech_thold;
    p.audio_ctx = o->audio_ctx;
    if (o->beam_size > 1)
        p.beam_search.beam_size = o->beam_size;
    p.initial_prompt = o->initial_prompt;
    if (o->language && o->language[0] && strcmp(o->language, "auto") != 0) {
        p.language = o->language;
        p.detect_language = false;
    } else {
        p.language = "auto";
    }
    abort_ctx ac = {o->abort_flag, o->timeout_ms ? monotonic_ms() + o->timeout_ms : 0};
    if (ac.flag || ac.deadline_ms) {
        p.abort_callback = abort_cb;
        p.abort_callback_user_data = &ac;
    }
    int rc = W.full_with_state((struct whisper_context *)ctx, (struct whisper_state *)state, p, samples, n);
    return rc != 0 && ac.deadline_ms && monotonic_ms() > ac.deadline_ms ? WS_TIMED_OUT : rc;
}
int ws_n_segments(void *state) {
    return W.n_segments((struct whisper_state *)state);
}
const char *ws_segment_text(void *state, int i) {
    return W.segment_text((struct whisper_state *)state, i);
}
float ws_segment_no_speech(void *state, int i) {
    return W.no_speech((struct whisper_state *)state, i);
}
float ws_segment_avg_logprob(void *ctx, void *state, int i) {
    whisper_token eot = W.token_eot((struct whisper_context *)ctx);
    int n = W.n_tokens((struct whisper_state *)state, i);
    double sum = 0;
    int count = 0;
    for (int t = 0; t < n; t++) {
        whisper_token_data d = W.token_data((struct whisper_state *)state, i, t);
        if (d.id < eot) {
            sum += d.plog;
            count++;
        }
    }
    return count ? (float)(sum / count) : 0;
}
const char *ws_lang(void *state) {
    int id = W.lang_id((struct whisper_state *)state);
    const char *s = id >= 0 ? W.lang_str(id) : NULL;
    return s ? s : "";
}
