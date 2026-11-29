/* obs#110 (camera-box#1553): the stall probe says where a slow frame went.
 *
 * strih-pp 28.11.2026: 'CG-obs' stalled ~100 ms twice. The receive thread's cache_video, the render
 * thread's tick and the JPEG XS encode all read ~100 ms, and the log could not say whether a lock
 * wait, an alloc, the copy, page faults or a descheduled thread took the time. libobs's stall probe
 * now hands a slow span's phases and thread rusage to a helper thread, which logs them with the
 * box's PSI / vmstat deltas. The test runs real libobs and libobs-opengl and makes each kind slow:
 *
 *   - an async video filter that sleeps 60 ms holds the source's async_mutex inside async_tick: the
 *     probe logs `async_tick 'probe-src'` with locked >= 50 ms, and the graphics loop line names
 *     the tick phase and the lagged frames;
 *   - a producer thread pushing frames every 4 ms meanwhile waits for that lock in cache_video: an
 *     `output_video 'probe-src'` line with lock_wait >= 20 ms and the thread rusage deltas;
 *   - a raw video callback that sleeps 40 ms once: a `video output thread` line naming it;
 *   - the start line reports getrusage(RUSAGE_THREAD)'s cost, and nothing was dropped.
 *
 *   stall-probe-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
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

/* ---- the log, kept ---- */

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

/* the largest value after `key` over the kept lines holding both parts (-1 = no such line) */
static double max_value(const char *part1, const char *part2, const char *key)
{
	double best = -1.0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++) {
		if (!strstr(lines[i], part1) || (part2 && !strstr(lines[i], part2)))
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

static size_t count_lines(const char *part1, const char *part2)
{
	size_t n = 0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++)
		if (strstr(lines[i], part1) && (!part2 || strstr(lines[i], part2)))
			n++;
	pthread_mutex_unlock(&log_mutex);
	return n;
}

/* the first kept line holding both parts, copied (empty = none) */
static void first_line(const char *part1, const char *part2, char *out, size_t n)
{
	out[0] = 0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++) {
		if (strstr(lines[i], part1) && (!part2 || strstr(lines[i], part2))) {
			snprintf(out, n, "%s", lines[i]);
			break;
		}
	}
	pthread_mutex_unlock(&log_mutex);
}

/* ---- an async source (frames pushed by a producer thread) ---- */

static const char *src_name(void *type_data)
{
	(void)type_data;
	return "probe async";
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

/* ---- an async video filter whose first frames take 60 ms (under the source's async_mutex) ---- */

static volatile long filter_slow_left = 3;
static volatile long filter_calls;

static const char *filter_name(void *type_data)
{
	(void)type_data;
	return "probe slow filter";
}

static void *filter_create(obs_data_t *settings, obs_source_t *source)
{
	(void)settings;
	return source;
}

static void filter_destroy(void *data)
{
	(void)data;
}

static struct obs_source_frame *filter_video(void *data, struct obs_source_frame *frame)
{
	(void)data;
	os_atomic_inc_long(&filter_calls);
	if (os_atomic_load_long(&filter_slow_left) > 0) {
		os_atomic_dec_long(&filter_slow_left);
		os_sleep_ms(60);
	}
	return frame;
}

/* ---- the producer: 64x64 BGRA frames every 4 ms ---- */

static volatile bool producer_stop;

static void *producer(void *arg)
{
	obs_source_t *src = arg;
	static uint8_t pixels[64 * 64 * 4];
	while (!producer_stop) {
		struct obs_source_frame f = {0};
		f.data[0] = pixels;
		f.linesize[0] = 64 * 4;
		f.width = 64;
		f.height = 64;
		f.format = VIDEO_FORMAT_BGRA;
		f.timestamp = os_gettime_ns();
		f.full_range = true;
		obs_source_output_video(src, &f);
		os_sleep_ms(4);
	}
	return NULL;
}

/* ---- a raw video callback that takes 40 ms once ---- */

static volatile long raw_calls;

/* static, as plugins' raw callbacks are: not in .dynsym, so the probe names it module+offset */
static void slow_raw_video(void *param, struct video_data *frame)
{
	(void)param;
	(void)frame;
	if (os_atomic_inc_long(&raw_calls) == 10)
		os_sleep_ms(40);
}

int main(int argc, char **argv)
{
	if (argc != 2) {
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

	/* the helper thread logs its start line before it arms the hot threads */
	for (int i = 0; i < 100 && !count_lines("stall-probe: started (obs#110)", NULL); i++)
		os_sleep_ms(20);
	char started[1024];
	first_line("stall-probe: started (obs#110)", NULL, started, sizeof(started));
	expect(started[0] != 0, "the probe logs its start line");
	expect(strstr(started, "slow >= 20.0 ms") != NULL, "the default slow bar is 20 ms");
	const double p50 = max_value("stall-probe: started", NULL, "getrusage(RUSAGE_THREAD) p50 ");
	fprintf(stderr, "getrusage(RUSAGE_THREAD) p50 %.2f us\n", p50);
	expect(p50 >= 0.0 && p50 < 20.0, "getrusage(RUSAGE_THREAD) costs under 20 us (p50) on this box");

	struct obs_source_info si = {0};
	si.id = "probe_async";
	si.type = OBS_SOURCE_TYPE_INPUT;
	si.output_flags = OBS_SOURCE_ASYNC_VIDEO;
	si.get_name = src_name;
	si.create = src_create;
	si.destroy = src_destroy;
	obs_register_source(&si);

	struct obs_source_info fi = {0};
	fi.id = "probe_slow_filter";
	fi.type = OBS_SOURCE_TYPE_FILTER;
	fi.output_flags = OBS_SOURCE_ASYNC_VIDEO;
	fi.get_name = filter_name;
	fi.create = filter_create;
	fi.destroy = filter_destroy;
	fi.filter_video = filter_video;
	obs_register_source(&fi);

	obs_source_t *src = obs_source_create("probe_async", "probe-src", NULL, NULL);
	obs_source_t *filter = obs_source_create("probe_slow_filter", "probe-filter", NULL, NULL);
	expect(src && filter, "the async source and its filter are created");
	obs_source_filter_add(src, filter);
	obs_set_output_source(0, src);

	struct video_scale_info conv = {0};
	conv.format = VIDEO_FORMAT_NV12;
	conv.width = 64;
	conv.height = 64;
	conv.range = VIDEO_RANGE_PARTIAL;
	conv.colorspace = VIDEO_CS_709;
	obs_add_raw_video_callback(&conv, slow_raw_video, NULL);

	pthread_t prod;
	pthread_create(&prod, NULL, producer, src);
	for (int i = 0; i < 150 && (os_atomic_load_long(&filter_slow_left) > 0 || os_atomic_load_long(&raw_calls) < 20);
	     i++)
		os_sleep_ms(20);
	os_sleep_ms(400); /* the helper's next drain + sample */
	producer_stop = true;
	pthread_join(prod, NULL);
	fprintf(stderr, "filter calls %ld, raw callbacks %ld\n", os_atomic_load_long(&filter_calls),
		os_atomic_load_long(&raw_calls));
	expect(os_atomic_load_long(&filter_slow_left) == 0, "the filter ran its three 60 ms frames");
	expect(os_atomic_load_long(&raw_calls) >= 10, "the raw video callback reached its slow call");

	/* async_tick held async_mutex across the filter */
	const double at_locked = max_value("stall-probe: async_tick 'probe-src'", NULL, "locked=");
	fprintf(stderr, "async_tick locked max %.2f ms\n", at_locked);
	expect(at_locked >= 50.0, "async_tick 'probe-src' is logged with locked >= 50 ms (the filter's 60 ms)");

	/* the producer waited for that lock in cache_video */
	const double ov_wait = max_value("stall-probe: output_video 'probe-src'", NULL, "lock_wait=");
	fprintf(stderr, "output_video lock_wait max %.2f ms\n", ov_wait);
	expect(ov_wait >= 20.0, "output_video 'probe-src' is logged with lock_wait >= 20 ms");
	char ov[2048];
	first_line("stall-probe: output_video 'probe-src'", "lock_wait=", ov, sizeof(ov));
	/* a lock wait, not the copy: the 64x64 copy stays tiny */
	const double ov_copy = ov[0] ? atof(strstr(ov, " copy=") + strlen(" copy=")) : -1.0;
	expect(ov_copy >= 0.0 && ov_copy < 5.0, "output_video's copy phase is not the wait (copy < 5 ms)");
	expect(strstr(ov, "| thread cpu=") && strstr(ov, " off_cpu=") && strstr(ov, " majflt=") &&
		       strstr(ov, " minflt=") && strstr(ov, " nvcsw=") && strstr(ov, " nivcsw="),
	       "output_video carries the receive thread's rusage deltas");
	expect(strstr(ov, "| box ") && strstr(ov, " pgmajfault=") && strstr(ov, " pswpin="),
	       "output_video carries the box window's vmstat deltas");
	/* the wait is off CPU: the thread's CPU time is far below the wall */
	const double ov_cpu = ov[0] ? atof(strstr(ov, "| thread cpu=") + strlen("| thread cpu=")) : -1.0;
	const double ov_wall = ov[0] ? atof(strstr(ov, " wall=") + strlen(" wall=")) : -1.0;
	fprintf(stderr, "output_video wall %.2f ms cpu %.2f ms\n", ov_wall, ov_cpu);
	expect(ov_cpu >= 0.0 && ov_cpu < ov_wall / 2.0, "a lock wait shows as off-CPU time (cpu < wall/2)");

	/* the graphics loop line names the tick phase and the lag */
	const double gr_tick = max_value("stall-probe: graphics loop", NULL, " tick=");
	const double gr_lagged = max_value("stall-probe: graphics loop", NULL, " lagged=");
	fprintf(stderr, "graphics loop tick max %.2f ms, lagged max %.0f\n", gr_tick, gr_lagged);
	expect(gr_tick >= 50.0, "the graphics loop line names tick >= 50 ms");
	expect(gr_lagged >= 1.0, "the graphics loop line counts the lagged frames");
	char gr[2048];
	first_line("stall-probe: graphics loop", " tick=", gr, sizeof(gr));
	expect(strstr(gr, " output=") && strstr(gr, " displays=") && strstr(gr, " sleep=") &&
		       strstr(gr, " past_deadline=") && strstr(gr, "| thread cpu="),
	       "the graphics loop line carries every phase and the thread rusage");

	/* the video output thread names the slow callback */
	char vol[2048];
	first_line("stall-probe: video output thread", "slowest=stall-probe-test+0x", vol, sizeof(vol));
	const char *ms = strstr(vol, "slowest=stall-probe-test+0x");
	const double vo_ms = ms && strchr(ms, ' ') ? atof(strchr(ms, ' ') + 1) : -1.0;
	fprintf(stderr, "video output slowest %.2f ms: %s\n", vo_ms, vol);
	expect(vo_ms >= 35.0,
	       "the video output thread line names the 40 ms static raw callback by module+offset, not a wrong symbol");

	obs_remove_raw_video_callback(slow_raw_video, NULL);
	obs_set_output_source(0, NULL);
	obs_source_filter_remove(src, filter);
	obs_source_release(filter);
	obs_source_release(src);
	obs_shutdown();

	/* the stop summary: nothing dropped */
	char summary[1024];
	first_line("stall-probe:", "dropped (queue full)", summary, sizeof(summary));
	expect(strstr(summary, ", 0 dropped (queue full)") != NULL, "the stop summary says 0 dropped");

	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	return failures ? 1 : 0;
}
