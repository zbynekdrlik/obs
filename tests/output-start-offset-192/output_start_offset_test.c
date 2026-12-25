/* obs#192: an output that starts keeps the real distance of its first sound to its first picture, and
 * logs it: `output-start-offset: output='rec' track=0 video_us=.. audio_us=.. audio_minus_video_ms=..
 * sound_shift_ms=..`, one line per audio track.
 *
 * A recording started while the stream runs uses the stream's video encoder and a new audio encoder.
 * The two are not paired, so the first audio packet is usually up to half its length away from the
 * first keyframe. libobs set both to 0, and the sound moved by that much against the picture.
 *
 * Real libobs and libobs-opengl at 30 fps, with encoders whose packets carry their own pts:
 *   - the stream's own start (paired encoders): the sound is not moved
 *   - recordings started on the running video encoder: the sound is not moved either, whether it
 *     starts before or after the picture, and the line equals what the received packets say
 *   - the same packets through the real Hybrid MP4 muxer (obs-outputs/mp4-mux.c): the finished file's
 *     edit list plays the sound at that distance, also in the next file of a split recording, whose
 *     packets go on counting from the recording's start
 *   - all of it also with audio priming (pts from -1024) and with B-frame timestamps (dts below pts)
 *
 *   output-start-offset-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
 *
 * Writes start-offset-192.mp4 and start-offset-192-next.mp4 in the current directory. Exit 0 = every check held. */

#include <obs-module.h>
#include <util/base.h>
#include <util/file-serializer.h>
#include <util/platform.h>
#include <util/threading.h>

#include "mp4-mux.h"

#include <inttypes.h>
#include <math.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define FRAME 1024
#define RATE 48000
#define FPS 30
#define MP4 "start-offset-192.mp4"
#define MP4_NEXT "start-offset-192-next.mp4"

/* one sample of the sound, in ms: the output's times are whole samples */
#define SAMPLE_MS (1000.0 / RATE)

/* mp4-mux.c is a part of the obs-outputs module */
OBS_DECLARE_MODULE()
bool obs_module_load(void)
{
	return true;
}
const char *obs_module_text(const char *lookup)
{
	return lookup;
}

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
	/* the recording's file */
	struct serializer file;
	struct mp4_mux *mux;
	/* the next file after a split at the second keyframe, and what it got first */
	struct serializer next_file;
	struct mp4_mux *next;
	int next_videos, next_audios;
	int64_t next_video_us, next_audio_us;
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

/* As mp4-output.c splits: the new file begins with a keyframe and the sound from its time on. */
static void next_file_packet(struct out *out, struct encoder_packet *packet)
{
	const int64_t us = packet->pts * 1000000 / packet->timebase_den;
	if (packet->type == OBS_ENCODER_VIDEO) {
		if (!out->next_videos && (!packet->keyframe || !out->video.have))
			return;
		if (!out->next_videos++)
			out->next_video_us = us;
	} else {
		if (!out->next_videos || us < out->next_video_us)
			return;
		if (!out->next_audios++)
			out->next_audio_us = us;
	}
	mp4_mux_submit_packet(out->next, packet);
}

static void out_packet(void *data, struct encoder_packet *packet)
{
	struct out *out = data;
	if (!packet)
		return;
	pthread_mutex_lock(&lock);
	if (out->mux)
		mp4_mux_submit_packet(out->mux, packet);
	if (out->next)
		next_file_packet(out, packet);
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
	if (strcmp(output_name, "rec") == 0) {
		expect(file_output_serializer_init(&out->file, MP4), "the recording's file opens");
		out->mux = mp4_mux_create(output, &out->file, 0, FLAVOR_MP4);
		expect(file_output_serializer_init(&out->next_file, MP4_NEXT), "the next file opens");
		out->next = mp4_mux_create(output, &out->next_file, 0, FLAVOR_MP4);
	}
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
	if (out->mux) {
		expect(mp4_mux_finalise(out->mux), "the recording's file is finished");
		mp4_mux_destroy(out->mux);
		out->mux = NULL;
		file_output_serializer_free(&out->file);
		expect(mp4_mux_finalise(out->next), "the next file is finished");
		mp4_mux_destroy(out->next);
		out->next = NULL;
		file_output_serializer_free(&out->next_file);
	}
	obs_output_release(output);
	obs_encoder_release(audio);
}

static uint32_t rb32(const uint8_t *p)
{
	return (uint32_t)p[0] << 24 | (uint32_t)p[1] << 16 | (uint32_t)p[2] << 8 | p[3];
}

/* The first box `type` in p[0..size). Returns its payload and sets *payload to its size. */
static const uint8_t *box(const uint8_t *p, size_t size, const char *type, size_t *payload)
{
	while (size >= 8) {
		uint64_t len = rb32(p);
		size_t head = 8;
		if (len == 1 && size >= 16) {
			len = (uint64_t)rb32(p + 8) << 32 | rb32(p + 12);
			head = 16;
		}
		if (len < head || len > size)
			return NULL;
		if (memcmp(p + 4, type, 4) == 0) {
			*payload = (size_t)len - head;
			return p + head;
		}
		p += len;
		size -= (size_t)len;
	}
	return NULL;
}

/* When the finished file plays its first sound packet, in ms on the movie's timeline: the empty edits
 * in front (movie timescale, 1000) less what the edit list skips of the track (track timescale). */
static bool mp4_sound_ms(const char *path, double *ms)
{
	bool found = false;
	long size = 0;
	FILE *f = fopen(path, "rb");
	if (!f)
		return false;
	if (fseek(f, 0, SEEK_END) == 0)
		size = ftell(f);
	rewind(f);
	uint8_t *data = size > 0 ? malloc((size_t)size) : NULL;
	if (data && fread(data, 1, (size_t)size, f) == (size_t)size) {
		size_t moov_size, trak_size, n, m;
		const uint8_t *moov = box(data, (size_t)size, "moov", &moov_size);
		const uint8_t *at = moov, *trak;
		while (moov && !found &&
		       (trak = box(at, moov_size - (size_t)(at - moov), "trak", &trak_size)) != NULL) {
			at = trak + trak_size;
			const uint8_t *mdia = box(trak, trak_size, "mdia", &n);
			const uint8_t *hdlr = mdia ? box(mdia, n, "hdlr", &m) : NULL;
			if (!hdlr || m < 12 || memcmp(hdlr + 8, "soun", 4) != 0)
				continue;
			const uint8_t *edts = box(trak, trak_size, "edts", &n);
			const uint8_t *elst = edts ? box(edts, n, "elst", &m) : NULL;
			if (!elst || m < 8 || elst[0] != 0)
				break;
			const uint32_t entries = rb32(elst + 4);
			*ms = 0;
			for (uint32_t i = 0; i < entries && 8 + (size_t)(i + 1) * 12 <= m && !found; i++) {
				const uint8_t *e = elst + 8 + (size_t)i * 12;
				const int32_t media_time = (int32_t)rb32(e + 4);
				if (media_time == -1) {
					*ms += rb32(e);
				} else {
					*ms -= media_time * 1000.0 / RATE;
					found = true;
				}
			}
		}
	}
	free(data);
	fclose(f);
	return found;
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

	/* Where the first sound lies against the keyframe is chance: up to half a packet either way when
	 * sound is queued on both sides, up to a frame after a keyframe that comes right after the start.
	 * So record until both were seen, not counting the priming. */
	bool before = false, after = false;
	for (int i = 1; i <= 60 && (i <= 6 || !before || !after); i++) {
		struct out *rec = start("rec", video);
		expect(lines_rec == i, "one line for each recording's start");
		expect(fabs(check_line(rec, video_start_us)) < 1.5 * SAMPLE_MS,
		       "a recording's start does not move the sound");
		pthread_mutex_lock(&lock);
		const double sound_ms = (double)(rec->audio.sys_us - video_start_us) / 1000.0 -
					(double)rec->video.pts * 1000.0 / FPS;
		pthread_mutex_unlock(&lock);
		before = before || sound_ms < -1.0;
		after = after || sound_ms > 1.0;
		/* the muxer never writes a track's last packet, so the next file needs more than one of each */
		bool split = false;
		for (int j = 0; j < 500 && !split; j++) {
			os_sleep_ms(10);
			pthread_mutex_lock(&lock);
			split = rec->next_videos > 2 && rec->next_audios > 2;
			pthread_mutex_unlock(&lock);
		}
		pthread_mutex_lock(&lock);
		const double next_ms = (double)(rec->next_audio_us - rec->next_video_us) / 1000.0;
		pthread_mutex_unlock(&lock);
		stop(rec);
		double file_ms = 0;
		expect(mp4_sound_ms(MP4, &file_ms), "the file has an edit list for the sound");
		fprintf(stderr, "file: the sound starts at %+.3f ms, in OBS it did at %+.3f ms\n", file_ms, sound_ms);
		expect(fabs(file_ms - sound_ms) < 0.5 + 1.5 * SAMPLE_MS, "the file plays the sound where it was");
		expect(split && mp4_sound_ms(MP4_NEXT, &file_ms), "the next file has an edit list for the sound");
		fprintf(stderr, "next file: the sound starts at %+.3f ms, in OBS it did at %+.3f ms\n", file_ms, next_ms);
		expect(fabs(file_ms - next_ms) < 0.5 + 1.5 * SAMPLE_MS, "the next file plays the sound where it was");
		os_sleep_ms(37);
	}
	expect(before && after, "recordings whose sound starts before and after the picture were both seen");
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
