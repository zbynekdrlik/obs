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
 *   - phase 2: I422 again with 2x blend deinterlacing, which samples the previous frame (uploaded from
 *     its own slot). Frame n has grey level n % 8 on its even rows and black on its odd rows. The
 *     shader's first half averages the current frame's row y with the previous frame's row y + 1, so
 *     one output row parity shows the current frame's level and the other the previous frame's; the
 *     second half shows the current level on both.
 *
 * In phases 0 and 1 every output frame must be one uniform colour of its phase: a slot the source
 * thread wrote while the GPU still read it, or a stale or foreign slot, shows as a mixed or wrong
 * frame. Both colours must reach the output, so each frame was uploaded. In phase 2 the previous
 * frame must be the current one's predecessor (or one before it, when the deinterlacer skipped a
 * frame): a previous frame's slot written with a newer frame shows a later level. The source's log
 * lines must name a pool for each layout, no buffer upload may fail, and the destroy line must count
 * almost every plane as uploaded from a slot.
 *
 * Then a second source sends UYVY frames 161 pixels wide. Its texture row (81 BGRA texels, 324 bytes)
 * is longer than the frame's line (322 bytes), so no plane fits a slot: every plane is copied as
 * before and counted as not fitting, and the pool must stay on (no "refused an upload" line).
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
#define ODD_W 161 /* UYVY: a texture row of 81 BGRA texels (324 bytes) against a 322-byte line */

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

static volatile long phase; /* 0 = I422 black / white, 1 = BGRA red / blue, 2 = I422 deinterlaced 2x */
static volatile long out_frames, out_mixed, out_a, out_b, out_other;

static bool near(int value, int want)
{
	return abs(value - want) <= 6;
}

/* phase 2: the grey levels, the rows read, and what each output frame showed */
#define LEVELS 8
#define ROW_EVEN 44
#define ROW_ODD 45
#define MAX_PAIRS 1024
static pthread_mutex_t pairs_mutex = PTHREAD_MUTEX_INITIALIZER;
static int pair_even[MAX_PAIRS], pair_odd[MAX_PAIRS];
static size_t pair_count;
static volatile long pairs_on; /* record this phase's frames (after the settle second) */

static uint8_t level_rgb(long n)
{
	return (uint8_t)(31 + 32 * (n % LEVELS)); /* 31 .. 255 */
}

/* the green of a row, or -1 when the row is not one value */
static int row_value(const struct video_data *frame, int y)
{
	const uint8_t *row = frame->data[0] + (size_t)y * frame->linesize[0];
	const int g = row[1];
	for (int x = 0; x < W; x += 5) {
		if (!near(row[x * 4 + 1], g))
			return -1;
	}
	return g;
}

static void raw_video_2x(const struct video_data *frame)
{
	os_atomic_inc_long(&out_frames);
	if (!os_atomic_load_long(&pairs_on))
		return;
	/* each row parity is one value from top to bottom */
	const int even = row_value(frame, ROW_EVEN), odd = row_value(frame, ROW_ODD);
	if (even < 0 || odd < 0 || row_value(frame, ROW_EVEN - 4) != even || row_value(frame, ROW_ODD - 4) != odd) {
		os_atomic_inc_long(&out_mixed);
		return;
	}
	pthread_mutex_lock(&pairs_mutex);
	if (pair_count < MAX_PAIRS) {
		pair_even[pair_count] = even;
		pair_odd[pair_count] = odd;
		pair_count++;
	}
	pthread_mutex_unlock(&pairs_mutex);
}

static int cmp_int(const void *a, const void *b)
{
	return *(const int *)a - *(const int *)b;
}

/* The output levels, learnt from the frames: the blend maps each source level to one output value
 * (linear light or not), the same for every row, so the even-row values fall into LEVELS clusters in
 * the levels' order. -1 when a value is in none. */
static int centre[LEVELS];
static int centres;

static void learn_levels(void)
{
	static int v[MAX_PAIRS];
	size_t n = pair_count;
	memcpy(v, pair_even, n * sizeof(int));
	qsort(v, n, sizeof(int), cmp_int);
	centres = 0;
	for (size_t i = 0; i < n;) {
		size_t j = i;
		while (j + 1 < n && v[j + 1] - v[j] <= 3)
			j++;
		if (centres < LEVELS)
			centre[centres] = v[(i + j) / 2];
		centres++;
		i = j + 1;
	}
}

static int level_of(int value)
{
	for (int i = 0; i < centres && i < LEVELS; i++) {
		if (near(value, centre[i]))
			return i;
	}
	return -1;
}

static void raw_video(void *param, struct video_data *frame)
{
	(void)param;
	if (os_atomic_load_long(&phase) == 2) {
		raw_video_2x(frame);
		return;
	}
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
		const long ph = os_atomic_load_long(&phase);
		if (ph == 2) {
			const uint8_t luma = (uint8_t)(16 + (level_rgb(n) * 219 + 127) / 255);
			for (int r = 0; r < H; r++)
				memset(y + (size_t)r * W, (r & 1) ? 16 : luma, W);
		} else if (ph != 1) {
			memset(y, (n & 1) ? 235 : 16, sizeof(y));
		}
		if (ph != 1) {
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

/* phase 2: every output frame's current and previous level. The output may be upside down, so the
 * row that shows the current frame is the one whose level the other trails. */
static void check_previous_frames(void)
{
	pthread_mutex_lock(&pairs_mutex);
	learn_levels();
	long trail[LEVELS] = {0}, lost = 0;
	for (size_t i = 0; i < pair_count; i++) {
		const int e = level_of(pair_even[i]), o = level_of(pair_odd[i]);
		if (e < 0 || o < 0) {
			lost++;
			continue;
		}
		trail[(e - o + LEVELS) % LEVELS]++; /* how far the odd row trails the even row */
	}
	const size_t frames = pair_count;
	pthread_mutex_unlock(&pairs_mutex);

	/* the even row is the current frame when the odd row trails by 1, else the picture is flipped */
	const bool flipped = trail[LEVELS - 1] > trail[1];
	const long same = trail[0];
	const long prev1 = flipped ? trail[LEVELS - 1] : trail[1];
	const long prev2 = flipped ? trail[LEVELS - 2] : trail[2];
	const long wrong = (long)frames - lost - same - prev1 - prev2;
	fprintf(stderr,
		"I422 deinterlaced 2x: %ld program frames, %zu read, %d output levels, %s; previous frame = "
		"current %ld, 1 before %ld, 2 before %ld, later or other %ld; no level %ld, mixed %ld\n",
		os_atomic_load_long(&out_frames), frames, centres, flipped ? "flipped" : "upright", same, prev1, prev2,
		wrong, lost, os_atomic_load_long(&out_mixed));
	expect(os_atomic_load_long(&out_frames) >= 90, "the program ran (>= 90 frames in 4 s)");
	expect(os_atomic_load_long(&out_mixed) == 0, "each row parity of a program frame is one value");
	expect(centres == LEVELS, "the program shows the 8 grey levels, each as one value");
	expect(lost == 0, "every row shows one of the levels");
	expect(wrong == 0, "the previous frame is never a later frame (its slot was not written while uploaded)");
	expect(prev1 >= 10, "the previous frame, uploaded from its slot, reaches the program");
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

	static const char *phase_name[3] = {"I422", "BGRA", "I422 deinterlaced 2x"};
	for (long ph = 0; ph < 3; ph++) {
		os_atomic_set_long(&phase, ph);
		if (ph == 2)
			obs_source_set_deinterlace_mode(src, OBS_DEINTERLACE_MODE_BLEND_2X);
		os_sleep_ms(1000); /* the new layout's pool and the frames already in flight */
		os_atomic_set_long(&out_frames, 0);
		os_atomic_set_long(&out_mixed, 0);
		os_atomic_set_long(&out_a, 0);
		os_atomic_set_long(&out_b, 0);
		os_atomic_set_long(&out_other, 0);
		os_atomic_set_long(&pairs_on, ph == 2);
		os_sleep_ms(4000);
		os_atomic_set_long(&pairs_on, 0);
		if (ph == 2) {
			check_previous_frames();
			continue;
		}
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
	expect(count_lines("no persistent upload buffer", NULL) == 0,
	       "Mesa's GL has an upload buffer (the pool is not turned off)");
	expect(count_lines("device_texture_set_image_from_buffer (GL) failed", NULL) == 0, "no buffer upload failed");
	expect(count_lines("async-slots 'slots-src':", "refused an upload") == 0, "the pool never turned itself off");
	expect(count_lines("async-slots 'slots-src': last ", "frames found no slot") >= 1,
	       "the 10 s line names the frames that found no slot (each new layout's first frames)");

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

	/* odd-width UYVY: the slot's line is shorter than the texture row; copied, counted, the pool on */
	obs_source_t *odd = obs_source_create("async_slots_test", "slots-odd", NULL, NULL);
	expect(odd != NULL, "the odd-width source is created");
	obs_set_output_source(0, odd);
	static uint8_t uyvy[(ODD_W * 2) * H];
	for (size_t i = 0; i < sizeof(uyvy); i += 2) {
		uyvy[i] = 128;     /* U or V */
		uyvy[i + 1] = 126; /* Y: mid grey */
	}
	for (int n = 0; n < 100; n++) {
		struct obs_source_frame f = {0};
		f.width = ODD_W;
		f.height = H;
		f.timestamp = os_gettime_ns();
		f.data[0] = uyvy;
		f.linesize[0] = ODD_W * 2;
		f.format = VIDEO_FORMAT_UYVY;
		f.full_range = false;
		video_format_get_parameters_for_format(VIDEO_CS_709, VIDEO_RANGE_PARTIAL, VIDEO_FORMAT_UYVY,
							f.color_matrix, f.color_range_min, f.color_range_max);
		obs_source_output_video(odd, &f);
		os_sleep_ms(20);
	}
	obs_set_output_source(0, NULL);
	obs_source_release(odd);
	for (int i = 0; i < 250 && !count_lines("async-slots 'slots-odd': destroyed", NULL); i++)
		os_sleep_ms(20);

	expect(count_lines("async-slots 'slots-odd': new layout", "UYVY 161x90") == 1, "a pool for the UYVY layout");
	expect(count_lines("async-slots 'slots-odd':", "refused an upload") == 0,
	       "a plane that does not fit a slot does not turn the pool off");
	expect(count_lines("device_texture_set_image_from_buffer (GL) failed", NULL) == 0,
	       "no buffer upload failed (odd width)");
	last_line("async-slots 'slots-odd': destroyed", destroyed, sizeof(destroyed));
	fprintf(stderr, "odd destroy line: %s\n", destroyed);
	const char *odd_up = strstr(destroyed, "planes uploaded ");
	const long odd_slot = odd_up ? atol(odd_up + strlen("planes uploaded ")) : -1;
	const char *odd_cp = strstr(destroyed, "from a slot / ");
	const long odd_copied = odd_cp ? atol(odd_cp + strlen("from a slot / ")) : -1;
	const char *odd_ms = strstr(destroyed, "slot(s); ");
	const long odd_misses = odd_ms ? atol(odd_ms + strlen("slot(s); ")) : -1;
	const char *odd_un = strstr(destroyed, " copied (");
	const long odd_unfit = odd_un ? atol(odd_un + strlen(" copied (")) : -1;
	expect(odd_slot == 0, "no odd-width plane is uploaded from a slot");
	/* the frames that found no slot (and the first, before the pool) are heap frames: copied, not
	 * counted as not fitting */
	expect(odd_misses >= 0 && odd_unfit >= 40 && odd_unfit <= odd_copied && odd_copied - odd_unfit <= odd_misses + 2,
	       "the odd-width slot planes are copied and counted as not fitting a slot (>= 40 in 2 s)");

	obs_shutdown();
	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	return failures ? 1 : 0;
}
