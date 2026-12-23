/* obs#192: `output-start-offset: output='rec' track=0 video_us=.. audio_us=.. audio_minus_video_ms=..
 * sound_shift_ms=..`, one line per audio track when an output sets its first packets to 0.
 *
 * A recording started while the stream runs uses the stream's video encoder and a new audio encoder.
 * The two are not paired, so the first audio packet is usually up to half its length away from the
 * first keyframe; libobs sets both to 0 and the sound moves by that much against the picture.
 *
 * Real libobs and libobs-opengl at 30 fps, with encoders whose packets carry their own pts:
 *   - the stream's own start (paired encoders): the sound is not moved
 *   - recordings started on the running video encoder: the line equals what the received packets say
 *   - all of it also with audio priming (pts from -1024) and with B-frame timestamps (dts below pts)
 *
 *   output-start-offset-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
 *
 * Exit 0 = every check held. */

#include <obs.h>
#include <util/base.h>
#include <util/platform.h>
#include <util/threading.h>

#include <inttypes.h>
#include <math.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>

#define FRAME 1024
#define RATE 48000
#define FPS 30

static int failures;

static void expect(bool ok, const char *what)
{
	fprintf(stderr, "%s: %s\n", ok ? "OK" : "FAIL", what);
	if (!ok)
		failures++;
}

struct line {
	int64_t video_us, audio_us;
	double diff_ms, shift_ms;
};

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct line last_line;
static int lines_stream, lines_rec;

static void log_line(int level, const char *fmt, va_list args, void *param)
{
	(void)param;
	char text[4096], output[64];
	struct line l;
	size_t track;
	int end = 0;
	vsnprintf(text, sizeof(text), fmt, args);
	fprintf(stderr, "[%d] %s\n", level, text);
	if (level != LOG_INFO ||
	    sscanf(text,
		   "output-start-offset: output='%63[^']' track=%zu video_us=%" SCNd64 " audio_us=%" SCNd64
		   " audio_minus_video_ms=%lf sound_shift_ms=%lf%n",
		   output, &track, &l.video_us, &l.audio_us, &l.diff_ms, &l.shift_ms, &end) != 6 ||
	    text[end] || track != 0)
		return;
	pthread_mutex_lock(&lock);
	last_line = l;
	if (strcmp(output, "stream") == 0)
		lines_stream++;
	else if (strcmp(output, "rec") == 0)
		lines_rec++;
	pthread_mutex_unlock(&lock);
}

/* what an output got first of each kind */
struct first {
	bool have;
	int64_t file_us; /* its time in the output */
	int64_t pts;     /* its pts as the encoder made it */
	int64_t sys_us;  /* libobs's system time of its dts */
};

struct out {
	obs_output_t *output;
	struct first video, audio;
};

static int64_t priming;  /* samples the audio encoder's pts starts below 0 */
static int64_t b_frames; /* frames the video encoder's dts starts below 0 */

struct enc {
	int64_t pts;
	int64_t frames;
};

static const char *name(void *type_data)
{
	(void)type_data;
	return "obs#192 test";
}

static void *enc_create(obs_data_t *settings, obs_encoder_t *encoder)
{
	(void)settings;
	(void)encoder;
	return bzalloc(sizeof(struct enc));
}

static void enc_destroy(void *data)
{
	bfree(data);
}

static size_t frame_size(void *data)
{
	(void)data;
	return FRAME;
}

static bool encode(struct enc *enc, int64_t pts, int64_t dts, struct encoder_packet *packet, bool *received)
{
	enc->pts = pts;
	packet->data = (uint8_t *)&enc->pts;
	packet->size = sizeof(enc->pts);
	packet->pts = pts;
	packet->dts = dts;
	*received = true;
	return true;
}

static bool encode_video(void *data, struct encoder_frame *frame, struct encoder_packet *packet, bool *received)
{
	struct enc *enc = data;
	packet->type = OBS_ENCODER_VIDEO;
	packet->keyframe = enc->frames++ % 7 == 0;
	return encode(enc, frame->pts, frame->pts - b_frames, packet, received);
}

static bool encode_audio(void *data, struct encoder_frame *frame, struct encoder_packet *packet, bool *received)
{
	packet->type = OBS_ENCODER_AUDIO;
	return encode(data, frame->pts - priming, frame->pts - priming, packet, received);
}

static struct out *created; /* the output out_create made last */

static void *out_create(obs_data_t *settings, obs_output_t *output)
{
	(void)settings;
	struct out *out = bzalloc(sizeof(*out));
	out->output = output;
	created = out;
	return out;
}

static bool out_start(void *data)
{
	struct out *out = data;
	return obs_output_can_begin_data_capture(out->output, 0) && obs_output_initialize_encoders(out->output, 0) &&
	       obs_output_begin_data_capture(out->output, 0);
}

static void out_stop(void *data, uint64_t ts)
{
	(void)ts;
	obs_output_end_data_capture(((struct out *)data)->output);
}

static void out_packet(void *data, struct encoder_packet *packet)
{
	struct out *out = data;
	if (!packet)
		return;
	pthread_mutex_lock(&lock);
	struct first *f = packet->type == OBS_ENCODER_VIDEO ? &out->video : &out->audio;
	if (!f->have) {
		f->have = true;
		f->file_us = packet->pts * 1000000 / packet->timebase_den;
		memcpy(&f->pts, packet->data, sizeof(f->pts));
		f->sys_us = packet->sys_dts_usec;
	}
	pthread_mutex_unlock(&lock);
}

static struct out *start(const char *output_name, obs_encoder_t *video)
{
	obs_encoder_t *audio = obs_audio_encoder_create("audio_192", output_name, NULL, 0, NULL);
	obs_encoder_set_audio(audio, obs_get_audio());
	obs_output_t *output = obs_output_create("test_192", output_name, NULL, NULL);
	struct out *out = created;
	obs_output_set_video_encoder(output, video);
	obs_output_set_audio_encoder(output, audio, 0);
	expect(obs_output_start(output), "the output starts");
	bool both = false;
	for (int i = 0; i < 500 && !both; i++) {
		os_sleep_ms(10);
		pthread_mutex_lock(&lock);
		both = out->video.have && out->audio.have;
		pthread_mutex_unlock(&lock);
	}
	expect(both, "the output gets picture and sound");
	return out;
}

static void stop(struct out *out)
{
	obs_output_t *output = out->output;
	obs_encoder_t *audio = obs_output_get_audio_encoder(output, 0);
	obs_output_force_stop(output);
	for (int i = 0; i < 300 && obs_output_active(output); i++)
		os_sleep_ms(10);
	expect(!obs_output_active(output), "the output stops");
	obs_output_release(output);
	obs_encoder_release(audio);
}

/* The logged line against the packets `out` got. `video_start_us`: the system time of the video
 * encoder's pts 0. Returns how far the sound moved. */
static double check_line(const struct out *out, int64_t video_start_us)
{
	pthread_mutex_lock(&lock);
	const struct line l = last_line;
	const struct first v = out->video, a = out->audio;
	pthread_mutex_unlock(&lock);
	const double video_us = (double)video_start_us + (double)v.pts * 1e6 / FPS;
	const double diff = ((double)a.sys_us - video_us) / 1000.0;
	const double shift = (double)(a.file_us - v.file_us) / 1000.0 - diff;
	fprintf(stderr, "packets: video %.0f us, audio %" PRId64 " us, apart %+.3f ms, sound moved %+.3f ms\n", video_us,
		a.sys_us, diff, shift);
	expect(fabs((double)l.video_us - video_us) < 5, "video_us is the first picture's time");
	expect(l.audio_us == a.sys_us, "audio_us is the first sound packet's time");
	expect(fabs(l.diff_ms - diff) < 0.01, "audio_minus_video_ms is their distance, with its sign");
	expect(fabs(l.shift_ms - shift) < 0.01, "sound_shift_ms is how far the sound moved");
	return shift;
}

static void run(int64_t audio_priming, int64_t video_b_frames)
{
	fprintf(stderr, "== priming %" PRId64 ", B-frames %" PRId64 "\n", audio_priming, video_b_frames);
	priming = audio_priming;
	b_frames = video_b_frames;
	lines_stream = lines_rec = 0;

	obs_encoder_t *video = obs_video_encoder_create("video_192", "video", NULL, NULL);
	obs_encoder_set_video(video, obs_get_video());
	struct out *stream = start("stream", video);
	/* the encoder's very first packet: libobs gives it the time of the first frame, which is pts 0 */
	expect(stream->video.pts == 0, "the stream begins with the video encoder's first frame");
	const int64_t video_start_us = stream->video.sys_us;
	expect(lines_stream == 1, "one line for the stream's start");
	expect(fabs(check_line(stream, video_start_us)) < 0.1, "the stream's own start does not move the sound");

	/* Half a packet when sound is queued on both sides of the keyframe. A keyframe that comes right
	 * after the start is older than the new encoder's first sound: libobs takes up to a frame. */
	const double most_ms = 1000.0 / FPS + (double)audio_priming * 1000.0 / RATE + 1.0;
	double most = 0;
	for (int i = 1; i <= 6; i++) {
		struct out *rec = start("rec", video);
		expect(lines_rec == i, "one line for each recording's start");
		const double shift = fabs(check_line(rec, video_start_us));
		expect(shift < most_ms, "the sound moves by no more than a frame and the priming");
		if (shift > most)
			most = shift;
		stop(rec);
		os_sleep_ms(37);
	}
	expect(most > 0.5, "a recording started on a running video encoder does move the sound");
	expect(lines_stream == 1, "a running stream logs nothing more");
	stop(stream);
	obs_encoder_release(video);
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

	struct obs_audio_info ai = {.samples_per_sec = RATE, .speakers = SPEAKERS_STEREO};
	struct obs_video_info ovi = {0};
	ovi.graphics_module = "libobs-opengl";
	ovi.fps_num = FPS;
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
	const bool ready = obs_reset_audio(&ai) && obs_reset_video(&ovi) == OBS_VIDEO_SUCCESS;
	expect(ready, "48 kHz audio and 64x64 NV12 video on libobs-opengl");
	if (!ready) {
		obs_shutdown();
		return 1;
	}

	struct obs_encoder_info ei = {0};
	ei.id = "video_192";
	ei.type = OBS_ENCODER_VIDEO;
	ei.codec = "h264";
	ei.get_name = name;
	ei.create = enc_create;
	ei.destroy = enc_destroy;
	ei.encode = encode_video;
	obs_register_encoder(&ei);
	ei.id = "audio_192";
	ei.type = OBS_ENCODER_AUDIO;
	ei.codec = "aac";
	ei.encode = encode_audio;
	ei.get_frame_size = frame_size;
	obs_register_encoder(&ei);
	struct obs_output_info oi = {0};
	oi.id = "test_192";
	oi.flags = OBS_OUTPUT_AV | OBS_OUTPUT_ENCODED;
	oi.encoded_video_codecs = "h264";
	oi.encoded_audio_codecs = "aac";
	oi.get_name = name;
	oi.create = out_create;
	oi.destroy = enc_destroy;
	oi.start = out_start;
	oi.stop = out_stop;
	oi.encoded_packet = out_packet;
	obs_register_output(&oi);

	run(0, 0);
	run(FRAME, 2);

	obs_shutdown();

	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	return failures ? 1 : 0;
}
