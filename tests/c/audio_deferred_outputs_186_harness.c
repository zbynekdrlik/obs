/* obs#186 -- live audio taps run before the encoders of a tick (tests/audio_deferred_outputs_186.rs).
 *
 * stream-snv, 23.12.2026: dante-input's TX tap, connected when the module loads, ran after the AAC
 * encoders of the stream and the recording, connected later, because a mix's callbacks run from the
 * last connected to the first. A tick with slow encoders (up to 19.3 ms) handed Dante its audio
 * 35 ms after the tick before, and the 22.7 ms FIFO ran dry.
 *
 * The REAL audio-io.c on a fake clock: every callback logs its letter and the time since the tick
 * was due, then takes its scripted time.
 *
 * Output: T<n> <letter>@<ms since the tick was due> ... in call order.
 */
#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "util/threading.h"
#include "util/platform.h"
#include "util/bmem.h"
#include "util/base.h"
#include "util/profiler.h"
#include "media-io/audio-resampler.h"

#include AUDIO_IO_C

static uint64_t fake_now = 1000000000ULL;
static uint64_t tick_due;
static int script_ticks;
static int tick;
static struct audio_output *harness_out;

uint64_t os_gettime_ns(void)
{
	return fake_now;
}

bool os_sleepto_ns_fast(uint64_t time_target)
{
	printf("%sT%d", tick ? "\n" : "", tick + 1);
	tick++;
	tick_due = time_target;
	if (time_target < fake_now)
		return false;
	fake_now = time_target;
	return true;
}

int os_event_try(os_event_t *event)
{
	(void)event;
	return script_ticks-- > 0 ? EAGAIN : 0;
}

int os_event_init(os_event_t **event, enum os_event_type type)
{
	(void)type;
	*event = NULL;
	return 0;
}

void os_event_destroy(os_event_t *event)
{
	(void)event;
}

int os_event_signal(os_event_t *event)
{
	(void)event;
	return 0;
}

void os_set_thread_name(const char *name)
{
	(void)name;
}

profiler_name_store_t *obs_get_profiler_name_store(void)
{
	return NULL;
}

const char *profile_store_name(profiler_name_store_t *store, const char *format, ...)
{
	(void)store;
	return format;
}

void profile_start(const char *name)
{
	(void)name;
}

void profile_end(const char *name)
{
	(void)name;
}

void profile_reenable_thread(void) {}

audio_resampler_t *audio_resampler_create(const struct resample_info *dst, const struct resample_info *src)
{
	(void)dst;
	(void)src;
	return NULL;
}

void audio_resampler_destroy(audio_resampler_t *resampler)
{
	(void)resampler;
}

bool audio_resampler_resample(audio_resampler_t *resampler, uint8_t *output[], uint32_t *out_frames,
			      uint64_t *ts_offset, const uint8_t *const input[], uint32_t in_frames)
{
	(void)resampler;
	(void)output;
	(void)out_frames;
	(void)ts_offset;
	(void)input;
	(void)in_frames;
	return true;
}

void *bmalloc(size_t size)
{
	return malloc(size ? size : 1);
}

void *brealloc(void *ptr, size_t size)
{
	return realloc(ptr, size ? size : 1);
}

void bfree(void *ptr)
{
	free(ptr);
}

void *bmemdup(const void *ptr, size_t size)
{
	void *out = bmalloc(size);
	if (size)
		memcpy(out, ptr, size);
	return out;
}

void blog(int log_level, const char *format, ...)
{
	(void)log_level;
	(void)format;
}

struct client {
	char letter;
	int ms;           /* how long its callback takes */
	int leaves_at;    /* the tick in which it disconnects itself, 0 = never */
};

static bool fake_mix(void *param, uint64_t start_ts, uint64_t end_ts, uint64_t *new_ts, uint32_t active_mixers,
		     struct audio_output_data *mixes)
{
	(void)param;
	(void)end_ts;
	(void)active_mixers;
	(void)mixes;
	*new_ts = start_ts;
	return true;
}

static void on_audio(void *param, size_t mix_idx, struct audio_data *data)
{
	struct client *c = param;
	(void)data;
	printf(" %c@%d", c->letter, (int)((fake_now - tick_due) / 1000000));
	fake_now += (uint64_t)c->ms * 1000000;
	if (c->leaves_at == tick)
		audio_output_disconnect(harness_out, mix_idx, on_audio, c);
}

int main(void)
{
	struct audio_output *out = bzalloc(sizeof(struct audio_output));
	/* D: the Dante tap, connected first. S and R: the stream's and the recording's encoder.
	 * N: a live output that connects after them. V: a live tap on another track. */
	struct client d = {'D', 0, 0}, s = {'S', 7, 0}, r = {'R', 12, 2}, n = {'N', 1, 0}, v = {'V', 0, 0};

	harness_out = out;
	out->info.name = "harness";
	out->info.format = AUDIO_FORMAT_FLOAT_PLANAR;
	out->info.samples_per_sec = 48000;
	out->info.speakers = SPEAKERS_STEREO;
	out->channels = 2;
	out->planes = 2;
	out->block_size = sizeof(float);
	out->input_cb = fake_mix;
	if (pthread_mutex_init_recursive(&out->input_mutex) != 0)
		return 2;
	if (!audio_output_connect(out, 0, NULL, on_audio, &d) || !audio_output_connect(out, 1, NULL, on_audio, &v) ||
	    !audio_output_connect_deferred(out, 0, NULL, on_audio, &s) ||
	    !audio_output_connect_deferred(out, 0, NULL, on_audio, &r) ||
	    !audio_output_connect(out, 0, NULL, on_audio, &n))
		return 3;
	/* connected already: a second connect of the same callback adds nothing, as upstream */
	if (audio_output_connect_deferred(out, 0, NULL, on_audio, &d))
		return 4;
	script_ticks = 3;
	audio_thread(out);
	printf("\n");
	return 0;
}
