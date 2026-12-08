/* obs#136 (strih-snv 2.12.2026): a newly connected receiver of the main NDI output '2ME PGM'
 * sometimes got video but 0 audio frames, and the log of that evening is gone. The output's 5 s
 * audit line now carries its audio side, so the next case shows whether obs was sending audio:
 * how many audio frames it sent, the slowest send, the longest gap between audio callbacks (a
 * stalled audio callback) and the receiver count the NDI SDK reports.
 *
 * Exit 0 = every check held. */

#include "ndi-output-audit.h"

#include <limits.h>
#include <stdio.h>
#include <string.h>

static int failures;

#define CHECK(cond, what)                                               \
	do {                                                            \
		const int ok_ = (cond) ? 1 : 0;                         \
		printf("%s %s\n", ok_ ? "ok  " : "FAIL", what);         \
		if (!ok_)                                               \
			failures++;                                     \
	} while (0)

#define MS 1000000ULL

int main(void)
{
	struct ndi_out_audio_audit a;
	ndi_out_audio_audit_init(&a);
	char w[NDI_OUT_AUDIO_WORDS_LEN];

	ndi_out_audio_words(&a, 0, w, sizeof w);
	CHECK(strcmp(w, " audio_sent=0 audio_send_max_ms=0.000 audio_gap_max_ms=0.0 connections=0") == 0,
	      "before any audio: zeros");

	/* 47 frames a second: 21.3 ms apart, one 0.4 ms send, then a 250 ms stall of the callback */
	uint64_t t = 1000 * MS;
	for (int i = 0; i < 10; i++) {
		ndi_out_audio_note(&a, t, t + 100000ULL);
		t += 21333333ULL;
	}
	ndi_out_audio_note(&a, t, t + 400000ULL);
	t += 250 * MS;
	ndi_out_audio_note(&a, t, t + 100000ULL);
	ndi_out_audio_words(&a, 2, w, sizeof w);
	printf("%s\n", w);
	CHECK(strcmp(w, " audio_sent=12 audio_send_max_ms=0.400 audio_gap_max_ms=250.0 connections=2") == 0,
	      "the window: 12 sent, slowest send 0.4 ms, a 250 ms callback gap, 2 receivers");

	/* the maxima are per window; the count keeps growing like the video counters */
	t += 21333333ULL;
	ndi_out_audio_note(&a, t, t + 200000ULL);
	ndi_out_audio_words(&a, 3, w, sizeof w);
	CHECK(strcmp(w, " audio_sent=13 audio_send_max_ms=0.200 audio_gap_max_ms=21.3 connections=3") == 0,
	      "the next window starts its maxima again; audio_sent is cumulative");

	/* no audio at all in a window: the gap since the last callback still shows */
	ndi_out_audio_words(&a, 3, w, sizeof w);
	CHECK(strcmp(w, " audio_sent=13 audio_send_max_ms=0.000 audio_gap_max_ms=0.0 connections=3") == 0,
	      "a window without audio reads 0 maxima and an unchanged count");

	/* a clock that goes back (never on a monotonic clock) is no gap and no send time */
	ndi_out_audio_note(&a, t - 5 * MS, t - 6 * MS);
	ndi_out_audio_words(&a, -1, w, sizeof w);
	CHECK(strcmp(w, " audio_sent=14 audio_send_max_ms=0.000 audio_gap_max_ms=0.0 connections=-1") == 0,
	      "a backward clock counts the send but adds no time; a failed connection read stays -1");

	/* a gap past a 32-bit long's microseconds is capped, never negative (Windows' long) */
	const uint64_t max_us = UINT64_MAX / 1000ULL;
	const long want = max_us > (uint64_t)LONG_MAX ? LONG_MAX : (long)max_us;
	CHECK(ndi_out_audio_us(UINT64_MAX) == want && want > 0 && ndi_out_audio_us(21333333ULL) == 21333,
	      "ns to us is positive and capped at LONG_MAX (32-bit long), exact below it");

	char small[8] = "kept";
	CHECK(ndi_out_audio_words(&a, 0, small, sizeof small) == 0 && small[0] == 0,
	      "an out too small takes an empty string, never a cut line");

	printf("%s\n", failures ? "ndi-output-audit: FAILED" : "ndi-output-audit: all checks passed");
	return failures ? 1 : 0;
}
