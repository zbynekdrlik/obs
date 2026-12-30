/* The OBS `dante_input` source (obs#1, camera-box#1485): Dante audio from the box's dlink device.
 *
 * The device belongs to the process, not to a source: it starts at module load when
 * ~/.camera-box/dante-input.toml exists (camera-box's deploy writes it) and stops at unload, so its
 * Dante subscriptions stay up whatever the scenes do. Without the file there is no device and no
 * source kind at all: the box behaves as before. Every source of the kind outputs the device's RX
 * channels. A raw audio callback hands OBS's mix to the device, which measures its level for the
 * status line (obs#177, obs#223); with `tx` in the file (obs#41) that is the track `tx_track`, and it
 * goes out on the device's TX channels. */

#define _GNU_SOURCE
#include <dlfcn.h>

#include <obs-module.h>
#include <util/darray.h>
#include <util/dstr.h>
#include <util/platform.h>
#include <util/threading.h>

#include <stdlib.h>

#include "dante_input.h"

OBS_DECLARE_MODULE()

#define DANTE_INPUT_ID "dante_input"
/* The most sources one block goes to at once (a scene collection has one, maybe two). */
#define DANTE_INPUT_MAX_SOURCES 16
/* A block stamp further than this from the system clock is re-anchored on it. */

static struct dante_input *device;
static uint32_t device_channels;
/* Written once after the start; the pump thread reads it (0: not known yet, the block is skipped). */
static volatile long device_rate;
static pthread_mutex_t sources_mutex = PTHREAD_MUTEX_INITIALIZER;
static DARRAY(obs_source_t *) sources;
static bool registered;
/* The dante-input-obs thread's own: the stamp the next block gets, and the re-anchors. */
/* The mix the plugin taps (dante_input_mix_track - 1); -1 while no raw audio callback is registered. */
static long tapped_mix = -1;

/* Set once the first block reached a source (logged once, the proof of life in OBS). */
static volatile long first_block_logged;

static enum speaker_layout layout_of(uint32_t channels)
{
	switch (channels) {
	case 1:
		return SPEAKERS_MONO;
	case 2:
		return SPEAKERS_STEREO;
	case 3:
		return SPEAKERS_2POINT1;
	case 4:
		return SPEAKERS_4POINT0;
	case 5:
		return SPEAKERS_4POINT1;
	case 6:
		return SPEAKERS_5POINT1;
	case 8:
		return SPEAKERS_7POINT1;
	default:
		return SPEAKERS_UNKNOWN;
	}
}

static void on_log(int level, const char *msg)
{
	blog(level, "%s", msg);
}

/* The device's OBS feeder thread, every chunk. obs#53 (camera-box issue 1527): the stamp is the
 * chunk's play time from dlink, which follows the Dante media clock's drift against os_gettime_ns
 * block by block, so the fork's stamp-placed ASRC lands the audio at one fixed latency. The old stamp
 * (first arrival + the sample count, re-anchored at 20 ms) stepped the A/V ~21 ms once an hour. The
 * system clock stamps a chunk only before the device has a media clock. */
static void on_audio(void *opaque, const float *const *planes, uint32_t channels, uint32_t frames,
		     uint64_t timestamp_ns)
{
	UNUSED_PARAMETER(opaque);
	uint32_t rate = (uint32_t)os_atomic_load_long(&device_rate);
	if (rate == 0)
		return;
	struct obs_source_audio audio = {0};
	for (uint32_t c = 0; c < channels && c < MAX_AV_PLANES; c++)
		audio.data[c] = (const uint8_t *)planes[c];
	audio.frames = frames;
	audio.speakers = layout_of(channels);
	audio.format = AUDIO_FORMAT_FLOAT_PLANAR;
	audio.samples_per_sec = rate;
	audio.timestamp = timestamp_ns ? timestamp_ns : os_gettime_ns();

	/* Strong refs under the lock, the output outside it: OBS's own locks are never taken while
	 * sources_mutex is held, so source create/destroy cannot deadlock against the pump. */
	obs_source_t *targets[DANTE_INPUT_MAX_SOURCES];
	size_t n = 0;
	pthread_mutex_lock(&sources_mutex);
	for (size_t i = 0; i < sources.num && n < DANTE_INPUT_MAX_SOURCES; i++) {
		obs_source_t *ref = obs_source_get_ref(sources.array[i]);
		if (ref)
			targets[n++] = ref;
	}
	pthread_mutex_unlock(&sources_mutex);
	for (size_t i = 0; i < n; i++) {
		obs_source_output_audio(targets[i], &audio);
		obs_source_release(targets[i]);
	}
	if (n > 0 && !os_atomic_set_long(&first_block_logged, 1))
		blog(LOG_INFO, "dante-input source: first block delivered (%u frames, %u channels at %u Hz, %zu source(s))",
		     frames, channels, rate, n);
}

/* obs#94 (camera-box#1527): the device's status thread, once a status line. The OBS mix's ticks a
 * dante_input source sat out (its buffer short of the tick, no log in libobs) and the mix guard's
 * re-anchors of a source behind the window (MIXED_LATE, camera-box issue 1425), each the worst of the
 * sources alive now: a source that is destroyed takes its counts with it. Both getters are plain reads:
 * no OBS lock is taken under sources_mutex. */
static void mix_counts(void *opaque, uint64_t *short_ticks, uint64_t *mixed_late)
{
	UNUSED_PARAMETER(opaque);
	uint64_t worst_short = 0, worst_late = 0;
	pthread_mutex_lock(&sources_mutex);
	for (size_t i = 0; i < sources.num; i++) {
		const uint64_t s = obs_source_get_audio_short_ticks(sources.array[i]);
		const uint64_t l = obs_source_get_audio_mixed_late_events(sources.array[i]);
		if (s > worst_short)
			worst_short = s;
		if (l > worst_late)
			worst_late = l;
	}
	pthread_mutex_unlock(&sources_mutex);
	*short_ticks = worst_short;
	*mixed_late = worst_late;
}

static const char *dante_input_name(void *type_data)
{
	UNUSED_PARAMETER(type_data);
	return "Dante input";
}

static void *dante_input_create(obs_data_t *settings, obs_source_t *source)
{
	UNUSED_PARAMETER(settings);
	pthread_mutex_lock(&sources_mutex);
	da_push_back(sources, &source);
	size_t n = sources.num;
	pthread_mutex_unlock(&sources_mutex);
	blog(LOG_INFO, "dante-input source: '%s' created (%zu source(s) now; device %s, %u channels at %u Hz)",
	     obs_source_get_name(source), n, device ? "kept" : "NOT running", device_channels,
	     (unsigned)os_atomic_load_long(&device_rate));
	return source;
}

static void dante_input_destroy(void *data)
{
	obs_source_t *source = data;
	pthread_mutex_lock(&sources_mutex);
	da_erase_item(sources, &source);
	size_t n = sources.num;
	pthread_mutex_unlock(&sources_mutex);
	blog(LOG_INFO, "dante-input source: destroyed (%zu source(s) left)", n);
}

static struct obs_source_info dante_input_info = {
	.id = DANTE_INPUT_ID,
	.type = OBS_SOURCE_TYPE_INPUT,
	.output_flags = OBS_SOURCE_AUDIO,
	.get_name = dante_input_name,
	.create = dante_input_create,
	.destroy = dante_input_destroy,
	.icon_type = OBS_ICON_TYPE_AUDIO_INPUT,
};

/* dlink may leave its pump running past its stop wait (it never kills a thread); with this module
 * held loaded for the process, that pump's code stays mapped even after OBS unloads us. */
static void pin_module(void)
{
	Dl_info info;
	if (dladdr((void *)obs_module_load, &info) && info.dli_fname &&
	    dlopen(info.dli_fname, RTLD_NOW | RTLD_NOLOAD | RTLD_NODELETE))
		blog(LOG_INFO, "dante-input start: %s held loaded for the process", info.dli_fname);
	else
		blog(LOG_WARNING, "dante-input start: could not hold the module loaded: %s", dlerror());
}

/* OBS's audio thread: the tapped mix as float planes, to the device. */
static void on_mix_audio(void *param, size_t mix_idx, struct audio_data *data)
{
	UNUSED_PARAMETER(param);
	UNUSED_PARAMETER(mix_idx);
	const float *planes[2] = {(const float *)data->data[0], (const float *)data->data[1]};
	dante_input_mix_push(device, planes, planes[1] ? 2 : 1, data->frames);
}

/* Taps the device's mix (its TX's track, track 1 without TX): OBS hands it at the device's mix rate,
 * stereo. */
static void start_mix_tap(void)
{
	uint32_t track = dante_input_mix_track(device);
	struct audio_convert_info conv = {
		.samples_per_sec = dante_input_mix_rate(device),
		.format = AUDIO_FORMAT_FLOAT_PLANAR,
		.speakers = SPEAKERS_STEREO,
	};
	size_t mix = track - 1;
	obs_add_raw_audio_callback(mix, &conv, on_mix_audio, NULL);
	tapped_mix = (long)mix;
	blog(LOG_INFO, "dante-input start: taps OBS track %u (mix %zu) at %u Hz", track, mix,
	     conv.samples_per_sec);
}

/* Untaps the mix before the device stops, so no push reaches a stopped device. */
static void stop_mix_tap(void)
{
	if (tapped_mix < 0)
		return;
	obs_remove_raw_audio_callback((size_t)tapped_mix, on_mix_audio, NULL);
	blog(LOG_INFO, "dante-input stop: untapped OBS mix %ld", tapped_mix);
	tapped_mix = -1;
}

bool obs_module_load(void)
{
	const char *home = getenv("HOME");
	struct dstr path = {0};
	dstr_printf(&path, "%s/.camera-box/dante-input.toml", home ? home : "");
	if (!home || !os_file_exists(path.array)) {
		blog(LOG_INFO, "dante-input start: no %s; no Dante device and no %s source (as before)",
		     path.array, DANTE_INPUT_ID);
		dstr_free(&path);
		return true;
	}

	dante_input_set_log(on_log);
	char err[512] = {0};
	/* device_rate is set before the first block can need it: the pump may run before
	 * dante_input_start returns, so on_audio skips blocks until it is set. */
	/* Owner, dstack #90: OBS keeps its own rate; dlink converts from the network's. */
	struct obs_audio_info ai = {0};
	uint32_t obs_rate = obs_get_audio_info(&ai) ? ai.samples_per_sec : 0;
	blog(LOG_INFO, "dante-input start: OBS audio runs at %u Hz", obs_rate);
	device = dante_input_start(path.array, obs_rate, on_audio, NULL, err, sizeof(err));
	if (device) {
		device_channels = dante_input_channels(device);
		os_atomic_set_long(&device_rate, (long)dante_input_sample_rate(device));
		dante_input_set_mix_probe(device, mix_counts, NULL);
		pin_module();
		start_mix_tap();
	} else {
		/* The source kind is still registered, so a scene that names it loads silent, not missing;
		 * the reason is in the log as `dante-input error:`. */
		blog(LOG_ERROR, "dante-input error: the device did not start from %s: %s", path.array, err);
	}
	obs_register_source(&dante_input_info);
	registered = true;
	blog(LOG_INFO, "dante-input start: source kind %s registered (device %s)", DANTE_INPUT_ID,
	     device ? "kept" : "NOT running");
	dstr_free(&path);
	return true;
}

void obs_module_unload(void)
{
	stop_mix_tap();
	if (device) {
		dante_input_stop(device);
		device = NULL;
	}
	if (!registered)
		return;
	pthread_mutex_lock(&sources_mutex);
	size_t left = sources.num;
	if (left == 0)
		da_free(sources);
	pthread_mutex_unlock(&sources_mutex);
	if (left)
		blog(LOG_WARNING, "dante-input stop: %zu source(s) still alive at unload; their list is kept", left);
	blog(LOG_INFO, "dante-input stop: module unloaded");
}

const char *obs_module_name(void)
{
	return "dante-input";
}

const char *obs_module_description(void)
{
	return "Dante audio input through dstack's dlink (obs#1)";
}
