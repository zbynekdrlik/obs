/* obs#171 (part of #163): an async source's frames reach the program from persistent upload slots.
 *
 * libobs keeps an async source's cached frames in slots of persistently mapped pixel buffers on GL
 * (libobs/obs-async-slots.h), so the graphics thread uploads them with glTexSubImage2D from the slot
 * instead of copying them. The test runs real libobs and libobs-opengl (under xvfb: Mesa, which has
 * GL_ARB_buffer_storage) with one async source as the program, read back as BGRA through a raw video
 * callback:
 *
 *   - phase 0: I422 frames alternating black / white every frame (the texrender conversion path);
 *   - phase 1: BGRA frames alternating red / blue (the one-plane CONVERT_NONE path, a new layout);
 *   - phase 2: I422 again with blend deinterlacing (the previous frame is uploaded from its slot too).
 *
 * Every output frame must be one uniform colour of its phase: a slot the source thread wrote while
 * the GPU still read it, or a stale or foreign slot, shows as a mixed or wrong frame. Both colours
 * must reach the output, so each frame was uploaded. The source's log lines must name a pool for each
 * layout, no buffer upload may fail, and the destroy line must count almost every plane as uploaded
 * from a slot.
 *
 *   async-slots-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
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

#define W 160
#define H 90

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

static size_t count_lines(const char *part1, const char *part2)
{
	size_t n = 0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++) {
		if (strstr(lines[i], part1) && (!part2 || strstr(lines[i], part2)))
			n++;
	}
	pthread_mutex_unlock(&log_mutex);
	return n;
}

static void last_line(const char *part, char *out, size_t size)
{
	out[0] = 0;
	pthread_mutex_lock(&log_mutex);
	for (size_t i = 0; i < line_count; i++) {
		if (strstr(lines[i], part))
			snprintf(out, size, "%s", lines[i]);
	}
	pthread_mutex_unlock(&log_mutex);
}

/* ---- the async source ---- */

static const char *src_name(void *type_data)
{
	(void)type_data;
	return "async slots test";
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

/* ---- the program, read back ---- */

static volatile long phase; /* 0 = I422 black / white, 1 = BGRA red / blue, 2 = I422 deinterlaced */
static volatile long out_frames, out_mixed, out_a, out_b, out_other;

static bool near(int value, int want)
{
	return abs(value - want) <= 6;
}

static void raw_video(void *param, struct video_data *frame)
{
	(void)param;
	const uint8_t *first = frame->data[0];
	const int b0 = first[0], g0 = first[1], r0 = first[2];
	bool uniform = true;
	for (int y = 0; y < H && uniform; y += 7) {
		const uint8_t *row = frame->data[0] + (size_t)y * frame->linesize[0];
		for (int x = 0; x < W; x += 5) {
			const uint8_t *p = row + x * 4;
			if (!near(p[0], b0) || !near(p[1], g0) || !near(p[2], r0)) {
				uniform = false;
				break;
			}
		}
	}
	os_atomic_inc_long(&out_frames);
	if (!uniform) {
		os_atomic_inc_long(&out_mixed);
		return;
	}
	const bool bgra = os_atomic_load_long(&phase) == 1;
	const bool a = bgra ? near(b0, 0) && near(g0, 0) && near(r0, 255) : near(b0, 0) && near(g0, 0) && near(r0, 0);
	const bool b = bgra ? near(b0, 255) && near(g0, 0) && near(r0, 0)
			    : near(b0, 255) && near(g0, 255) && near(r0, 255);
	os_atomic_inc_long(a ? &out_a : b ? &out_b : &out_other);
}

/* ---- the producer: 50 frames/s against the 30 fps program, so both colours reach it ---- */

static volatile bool producer_stop;

static void *producer(void *arg)
{
	obs_source_t *src = arg;
	static uint8_t y[W * H], u[W / 2 * H], v[W / 2 * H], bgra[W * H * 4];
	long n = 0;
	while (!producer_stop) {
		struct obs_source_frame f = {0};
		f.width = W;
		f.height = H;
		f.timestamp = os_gettime_ns();
		if (os_atomic_load_long(&phase) != 1) {
			memset(y, (n & 1) ? 235 : 16, sizeof(y));
			memset(u, 128, sizeof(u));
			memset(v, 128, sizeof(v));
			f.data[0] = y;
			f.data[1] = u;
			f.data[2] = v;
			f.linesize[0] = W;
			f.linesize[1] = W / 2;
			f.linesize[2] = W / 2;
			f.format = VIDEO_FORMAT_I422;
			f.full_range = false;
			video_format_get_parameters_for_format(VIDEO_CS_709, VIDEO_RANGE_PARTIAL, VIDEO_FORMAT_I422,
								f.color_matrix, f.color_range_min, f.color_range_max);
		} else {
			for (size_t i = 0; i < sizeof(bgra); i += 4) {
				bgra[i + 0] = (n & 1) ? 255 : 0;
				bgra[i + 1] = 0;
				bgra[i + 2] = (n & 1) ? 0 : 255;
				bgra[i + 3] = 255;
			}
			f.data[0] = bgra;
			f.linesize[0] = W * 4;
			f.format = VIDEO_FORMAT_BGRA;
			f.full_range = true;
		}
		obs_source_output_video(src, &f);
		n++;
		os_sleep_ms(20);
	}
	return NULL;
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
	ovi.base_width = W;
	ovi.base_height = H;
	ovi.output_width = W;
	ovi.output_height = H;
	ovi.output_format = VIDEO_FORMAT_BGRA;
	ovi.adapter = 0;
	ovi.gpu_conversion = true;
	ovi.colorspace = VIDEO_CS_709;
	ovi.range = VIDEO_RANGE_FULL;
	ovi.scale_type = OBS_SCALE_POINT;
	const int reset = obs_reset_video(&ovi);
	expect(reset == OBS_VIDEO_SUCCESS, "obs_reset_video 160x90 BGRA on libobs-opengl");
	if (reset != OBS_VIDEO_SUCCESS) {
		obs_shutdown();
		return 1;
	}

	struct obs_source_info si = {0};
	si.id = "async_slots_test";
	si.type = OBS_SOURCE_TYPE_INPUT;
	si.output_flags = OBS_SOURCE_ASYNC_VIDEO;
	si.get_name = src_name;
	si.create = src_create;
	si.destroy = src_destroy;
	obs_register_source(&si);

	obs_source_t *src = obs_source_create("async_slots_test", "slots-src", NULL, NULL);
	expect(src != NULL, "the async source is created");
	obs_set_output_source(0, src);

	struct video_scale_info conv = {0};
	conv.format = VIDEO_FORMAT_BGRA;
	conv.width = W;
	conv.height = H;
	conv.range = VIDEO_RANGE_FULL;
	conv.colorspace = VIDEO_CS_709;
	obs_add_raw_video_callback(&conv, raw_video, NULL);

	pthread_t prod;
	pthread_create(&prod, NULL, producer, src);

	static const char *phase_name[3] = {"I422", "BGRA", "I422 deinterlaced"};
	for (long ph = 0; ph < 3; ph++) {
		os_atomic_set_long(&phase, ph);
		if (ph == 2)
			obs_source_set_deinterlace_mode(src, OBS_DEINTERLACE_MODE_BLEND);
		os_sleep_ms(1000); /* the new layout's pool and the frames already in flight */
		os_atomic_set_long(&out_frames, 0);
		os_atomic_set_long(&out_mixed, 0);
		os_atomic_set_long(&out_a, 0);
		os_atomic_set_long(&out_b, 0);
		os_atomic_set_long(&out_other, 0);
		os_sleep_ms(4000);
		fprintf(stderr, "%s: %ld program frames, %ld of colour A, %ld of colour B, %ld other, %ld mixed\n",
			phase_name[ph], os_atomic_load_long(&out_frames), os_atomic_load_long(&out_a),
			os_atomic_load_long(&out_b), os_atomic_load_long(&out_other), os_atomic_load_long(&out_mixed));
		expect(os_atomic_load_long(&out_frames) >= 90, "the program ran (>= 90 frames in 4 s)");
		expect(os_atomic_load_long(&out_mixed) == 0, "no program frame mixes two frames");
		expect(os_atomic_load_long(&out_other) == 0, "every program frame is one of the phase's two colours");
		expect(os_atomic_load_long(&out_a) >= 10 && os_atomic_load_long(&out_b) >= 10,
		       "both colours reach the program: every frame is uploaded");
	}

	producer_stop = true;
	pthread_join(prod, NULL);
	obs_remove_raw_video_callback(raw_video, NULL);
	obs_set_output_source(0, NULL);
	obs_source_release(src);
	for (int i = 0; i < 250 && !count_lines("async-slots 'slots-src': destroyed", NULL); i++)
		os_sleep_ms(20);

	expect(count_lines("async-slots 'slots-src': new layout", "I422 160x90") >= 2,
	       "a pool for the I422 layout, made again after the BGRA phase");
	expect(count_lines("async-slots 'slots-src': new layout", "BGRA 160x90") == 1, "a pool for the BGRA layout");
	expect(count_lines("async-slots 'slots-src':", "no persistent upload buffer") == 0,
	       "Mesa's GL has an upload buffer (the pool is not turned off)");
	expect(count_lines("gs_texture_set_image_from_buffer (GL) failed", NULL) == 0, "no buffer upload failed");

	char destroyed[1024];
	last_line("async-slots 'slots-src': destroyed", destroyed, sizeof(destroyed));
	fprintf(stderr, "destroy line: %s\n", destroyed);
	const char *up = strstr(destroyed, "planes uploaded ");
	const long from_slot = up ? atol(up + strlen("planes uploaded ")) : -1;
	const char *cp = strstr(destroyed, "from a slot / ");
	const long copied = cp ? atol(cp + strlen("from a slot / ")) : -1;
	expect(from_slot >= 600, "planes uploaded from a slot (3 phases x ~150 ticks, 1-3 planes, prev frames too)");
	expect(copied >= 0 && copied * 10 < from_slot,
	       "under a tenth of the planes copied (the frames before each layout's first slot)");

	obs_shutdown();
	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	return failures ? 1 : 0;
}
