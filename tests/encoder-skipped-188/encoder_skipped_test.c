/* obs#188: `program-render-audit: ... total=150 skipped=N`, the frames the video outputs skipped in
 * the window because an encoder was late. `lagged` is the render: a frame rendered in time that the
 * encoder could not take is repeated in the stream and in the recording, and only OBS's closing
 * summary said so.
 *
 * Real libobs and libobs-opengl at 30 fps, with a raw and a texture (GPU) video encoder that take 0
 * or 100 ms a frame, on the main mix and on a GPU-rescale mix (as stream-snv's recording), which has a
 * skipped counter of its own:
 *   - fast: skipped=0, also when the render stalls (that is lagged, and only lagged)
 *   - held back: most of a window's 150 frames are skipped (the encoder's 10 frames a second are mostly
 *     repeats), each counted when it is missed
 *   - nothing encodes: skipped=0
 *
 *   encoder-skipped-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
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

/* the audit lines seen, and the last one's lagged= and skipped= (-1 = the token is not there) */
static volatile long audit_lines;
static volatile long audit_lagged = -1;
static volatile long audit_skipped = -1;

static void log_line(int level, const char *fmt, va_list args, void *param)
{
	(void)param;
	char line[4096];
	vsnprintf(line, sizeof(line), fmt, args);
	fprintf(stderr, "[%d] %s\n", level, line);
	if (strncmp(line, "program-render-audit: ", 22) != 0)
		return;
	const char *lagged = strstr(line, " lagged=");
	os_atomic_set_long(&audit_lagged, lagged ? atol(lagged + 8) : -1);
	/* appended last: nothing follows the number */
	const char *token = strstr(line, " skipped=");
	char *end = NULL;
	const long n = token ? strtol(token + 9, &end, 10) : -1;
	os_atomic_set_long(&audit_skipped, end && !*end ? n : -1);
	os_atomic_inc_long(&audit_lines);
}

static void next_audit_line(void)
{
	const long from = os_atomic_load_long(&audit_lines);
	for (int i = 0; i < 1000 && os_atomic_load_long(&audit_lines) == from; i++)
		os_sleep_ms(10);
	expect(os_atomic_load_long(&audit_lines) > from, "the audit line keeps coming every 5 s");
}

/* skipped= of a 5 s window that lies wholly after this call; `stall`: the render waits 300 ms in it */
static long next_whole_window(bool stall)
{
	next_audit_line();
	if (stall) {
		obs_enter_graphics();
		os_sleep_ms(300);
		obs_leave_graphics();
	}
	next_audit_line();
	return os_atomic_load_long(&audit_skipped);
}

static volatile long encode_ms;
static volatile long encoded;

static const char *name(void *type_data)
{
	(void)type_data;
	return "obs#188 test";
}

static void *enc_create(obs_data_t *settings, obs_encoder_t *encoder)
{
	(void)settings;
	return encoder;
}

static void ignore(void *data)
{
	(void)data;
}

static bool enc_encode(void *data, struct encoder_frame *frame, struct encoder_packet *packet, bool *received)
{
	(void)data;
	(void)frame;
	(void)packet;
	*received = false;
	os_atomic_inc_long(&encoded);
	os_sleep_ms((uint32_t)os_atomic_load_long(&encode_ms));
	return true;
}

static bool enc_encode_texture(void *data, struct encoder_texture *texture, int64_t pts, uint64_t lock_key,
			       uint64_t *next_key, struct encoder_packet *packet, bool *received)
{
	(void)texture;
	(void)pts;
	*next_key = lock_key;
	return enc_encode(data, NULL, packet, received);
}

static void *out_create(obs_data_t *settings, obs_output_t *output)
{
	(void)settings;
	return output;
}

static bool out_start(void *data)
{
	obs_output_t *output = data;
	return obs_output_can_begin_data_capture(output, 0) && obs_output_initialize_encoders(output, 0) &&
	       obs_output_begin_data_capture(output, 0);
}

static void out_stop(void *data, uint64_t ts)
{
	(void)ts;
	obs_output_end_data_capture(data);
}

static void out_packet(void *data, struct encoder_packet *packet)
{
	(void)data;
	(void)packet;
}

/* One session of the encoder `id`, `ms` a frame, on the main mix or on a GPU-rescale mix of its own.
 * Returns skipped= of a whole window inside it. */
static long session(const char *id, long ms, bool rescaled, bool stall)
{
	os_atomic_set_long(&encode_ms, ms);
	os_atomic_set_long(&encoded, 0);
	obs_encoder_t *enc = obs_video_encoder_create(id, "enc", NULL, NULL);
	obs_output_t *out = obs_output_create("test_188", "out", NULL, NULL);
	obs_encoder_set_video(enc, obs_get_video());
	if (rescaled) {
		obs_encoder_set_scaled_size(enc, 32, 32);
		obs_encoder_set_gpu_scale_type(enc, OBS_SCALE_BICUBIC);
	}
	obs_output_set_video_encoder(out, enc);
	expect(obs_output_start(out), "the test output starts");
	const long skipped = next_whole_window(stall);
	expect(!stall || os_atomic_load_long(&audit_lagged) > 0, "the stalled render shows as lagged");
	expect((obs_encoder_video(enc) != obs_get_video()) == rescaled, "the encoder runs on the mix the case names");
	fprintf(stderr, "session %s %ld ms a frame, %s mix: encoded %ld, lagged=%ld skipped=%ld\n", id, ms,
		rescaled ? "rescale" : "main", os_atomic_load_long(&encoded), os_atomic_load_long(&audit_lagged), skipped);
	expect(os_atomic_load_long(&encoded) > 50, "the encoder got frames");
	os_atomic_set_long(&encode_ms, 0); /* a held-back encoder keeps the lock the stop needs */
	obs_output_force_stop(out);
	for (int i = 0; i < 300 && obs_output_active(out); i++)
		os_sleep_ms(10);
	expect(!obs_output_active(out), "the test output stops");
	obs_output_release(out);
	obs_encoder_release(enc);
	return skipped;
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

	struct obs_encoder_info ei = {0};
	ei.id = "raw_188";
	ei.type = OBS_ENCODER_VIDEO;
	ei.codec = "h264";
	ei.get_name = name;
	ei.create = enc_create;
	ei.destroy = ignore;
	ei.encode = enc_encode;
	obs_register_encoder(&ei);
	ei.id = "texture_188";
	ei.caps = OBS_ENCODER_CAP_PASS_TEXTURE;
	ei.encode = NULL;
	ei.encode_texture2 = enc_encode_texture;
	obs_register_encoder(&ei);
	struct obs_output_info oi = {0};
	oi.id = "test_188";
	oi.flags = OBS_OUTPUT_VIDEO | OBS_OUTPUT_ENCODED;
	oi.encoded_video_codecs = "h264";
	oi.get_name = name;
	oi.create = out_create;
	oi.destroy = ignore;
	oi.start = out_start;
	oi.stop = out_stop;
	oi.encoded_packet = out_packet;
	obs_register_output(&oi);

	obs_enter_graphics();
	expect(gs_nv12_available(), "the texture encoder gets textures");
	obs_leave_graphics();

	expect(session("raw_188", 0, false, true) == 0, "raw, fast, the render stalls: skipped=0");
	expect(session("texture_188", 0, false, true) == 0, "texture, fast, the render stalls: skipped=0");
	expect(session("raw_188", 100, true, false) > 75, "raw, held back on a GPU-rescale mix: most are skipped");
	expect(session("texture_188", 100, true, false) > 75, "texture, held back on a GPU-rescale mix: most are skipped");
	expect(session("raw_188", 100, false, false) > 75, "raw, held back on the main mix: most are skipped");
	expect(session("texture_188", 100, false, false) > 75, "texture, held back on the main mix: most are skipped");
	expect(next_whole_window(false) == 0, "after it nothing encodes: skipped=0");

	obs_shutdown();

	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	return failures ? 1 : 0;
}
