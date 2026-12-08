/* obs#103 (stream-snv 7.12.2026): one dante-input tx_underrun at each stream start and stop.
 *
 * The log at both edges: `mixes-mutex: output_frames held obs->video.mixes_mutex 35.0 ms` (31.2 ms
 * at the stop), next to `gpu-encode: ... starts the encode thread` / `... encode thread ended at
 * stop`. start_gpu_encode / stop_gpu_encode hold the graphics lock for the encode thread's setup and
 * free; the graphics thread took mixes_mutex first and then waited for graphics inside output_frame,
 * so the audio thread (it builds each tick's render order under mixes_mutex) waited too.
 *
 * The test runs real libobs and libobs-opengl. A thread holds the graphics lock 80 ms, three times,
 * the way a GPU-encode start or stop does, taking it while the graphics thread runs the source tick. The graphics loop does wait (its output phase reads
 * >= 50 ms) but no `mixes-mutex: output_frames held` line appears: mixes_mutex was not held across
 * that wait.
 *
 *   mixes-graphics-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
 *
 * Exit 0 = every check held. */

#include <obs.h>
#include <util/base.h>
#include <util/platform.h>
#include <util/threading.h>

#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures;

static void expect(bool ok, const char *what)
{
	fprintf(stderr, "%s: %s\n", ok ? "OK" : "FAIL", what);
	if (!ok)
		failures++;
}

#define MAX_LINES 8192
static pthread_mutex_t log_mutex = PTHREAD_MUTEX_INITIALIZER;
static char *lines[MAX_LINES];
static size_t line_count;

static void log_line(int level, const char *fmt, va_list args, void *param)
{
	(void)param;
	char line[4096];
	vsnprintf(line, sizeof(line), fmt, args);
	fprintf(stderr, "[%d] %s\n", level, line);
	pthread_mutex_lock(&log_mutex);
	if (line_count < MAX_LINES)
		lines[line_count++] = strdup(line);
	pthread_mutex_unlock(&log_mutex);
}

static size_t count_lines(const char *part)
{
	size_t n = 0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++)
		if (strstr(lines[i], part))
			n++;
	pthread_mutex_unlock(&log_mutex);
	return n;
}

/* the largest value after `key` over the kept lines holding `part` (-1 = no such line) */
static double max_value(const char *part, const char *key)
{
	double best = -1.0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++) {
		if (!strstr(lines[i], part))
			continue;
		const char *v = strstr(lines[i], key);
		if (!v)
			continue;
		const double x = atof(v + strlen(key));
		if (x > best)
			best = x;
	}
	pthread_mutex_unlock(&log_mutex);
	return best;
}

/* A source whose video_tick (the graphics thread's tick phase, outside the graphics lock) hands the
 * holder its turn and lingers 10 ms, so the holder owns the graphics lock when the graphics thread
 * reaches output_frames, as a GPU-encode start / stop did on stream-snv. */
static os_event_t *tick_reached;
static volatile long arm_left;
static volatile long ticks;

static const char *src_name(void *type_data)
{
	(void)type_data;
	return "tick hand-off";
}

static void *src_create(obs_data_t *settings, obs_source_t *source)
{
	(void)settings;
	return source;
}

static void src_destroy(void *data)
{
	(void)data;
}

static void src_tick(void *data, float seconds)
{
	(void)data;
	(void)seconds;
	os_atomic_inc_long(&ticks);
	if (os_atomic_load_long(&arm_left) > 0 && os_atomic_dec_long(&arm_left) >= 0) {
		os_event_signal(tick_reached);
		os_sleep_ms(10);
	}
}

/* a GPU-encode start / stop: the graphics lock held 80 ms */
static double held_min_ms = 1e9;

static void *hold_graphics(void *arg)
{
	(void)arg;
	for (int i = 0; i < 3; i++) {
		os_sleep_ms(300);
		os_atomic_set_long(&arm_left, 1);
		if (os_event_timedwait(tick_reached, 3000) != 0) {
			fprintf(stderr, "FAIL: the source tick never came\n");
			os_atomic_set_long(&arm_left, 0);
			continue;
		}
		obs_enter_graphics();
		const uint64_t t0 = os_gettime_ns();
		os_sleep_ms(80);
		const double held = (double)(os_gettime_ns() - t0) / 1e6;
		obs_leave_graphics();
		if (held < held_min_ms)
			held_min_ms = held;
	}
	return NULL;
}

int main(int argc, char **argv)
{
	if (argc < 2) {
		fprintf(stderr, "usage: %s <libobs data dir>\n", argv[0]);
		return 2;
	}
	base_set_log_handler(log_line, NULL);

	if (!obs_startup("en-US", NULL, NULL)) {
		fprintf(stderr, "FAIL: obs_startup\n");
		return 1;
	}
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
	obs_add_data_path(argv[1]);
#pragma GCC diagnostic pop

	struct obs_video_info ovi = {0};
	ovi.graphics_module = "libobs-opengl";
	ovi.fps_num = 30;
	ovi.fps_den = 1;
	ovi.base_width = 64;
	ovi.base_height = 64;
	ovi.output_width = 64;
	ovi.output_height = 64;
	ovi.output_format = VIDEO_FORMAT_NV12;
	ovi.adapter = 0;
	ovi.gpu_conversion = true;
	ovi.colorspace = VIDEO_CS_709;
	ovi.range = VIDEO_RANGE_PARTIAL;
	ovi.scale_type = OBS_SCALE_BICUBIC;
	const int reset = obs_reset_video(&ovi);
	expect(reset == OBS_VIDEO_SUCCESS, "obs_reset_video 64x64 NV12 on libobs-opengl");
	if (reset != OBS_VIDEO_SUCCESS) {
		obs_shutdown();
		return 1;
	}

	os_event_init(&tick_reached, OS_EVENT_TYPE_AUTO);
	struct obs_source_info si = {0};
	si.id = "tick_hand_off";
	si.type = OBS_SOURCE_TYPE_INPUT;
	si.output_flags = 0; /* no video: only its tick matters (a video source needs get_width) */
	si.get_name = src_name;
	si.create = src_create;
	si.destroy = src_destroy;
	si.video_tick = src_tick;
	obs_register_source(&si);
	obs_source_t *src = obs_source_create("tick_hand_off", "tick-src", NULL, NULL);
	expect(src != NULL, "the tick hand-off source is created");
	obs_set_output_source(0, src);

	os_sleep_ms(500); /* the graphics loop runs, the stall probe is armed */

	pthread_t holder;
	pthread_create(&holder, NULL, hold_graphics, NULL);
	pthread_join(holder, NULL);
	os_sleep_ms(400); /* the probe helper's next drain */

	fprintf(stderr, "source ticks %ld\n", os_atomic_load_long(&ticks));
	expect(os_atomic_load_long(&ticks) > 10, "the hand-off source is ticked by the graphics loop");
	fprintf(stderr, "graphics held min %.1f ms\n", held_min_ms);
	expect(held_min_ms >= 75.0, "the holder kept the graphics lock 80 ms each time");

	const double output_ms = max_value("stall-probe: graphics loop", " output=");
	fprintf(stderr, "graphics loop output phase max %.2f ms\n", output_ms);
	expect(output_ms >= 50.0, "the graphics loop's output phase waited for the held graphics lock (>= 50 ms)");

	const size_t held_lines = count_lines("mixes-mutex: output_frames held");
	const double held_ms = max_value("mixes-mutex: output_frames held", "mixes_mutex ");
	fprintf(stderr, "mixes-mutex output_frames lines %zu, max %.1f ms\n", held_lines, held_ms);
	expect(held_lines == 0, "output_frames never holds mixes_mutex across the graphics wait (obs#103)");

	obs_set_output_source(0, NULL);
	obs_source_release(src);
	obs_shutdown();
	os_event_destroy(tick_reached);

	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	return failures ? 1 : 0;
}
