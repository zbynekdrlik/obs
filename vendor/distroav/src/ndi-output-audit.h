/* obs#136 (strih-snv 2.12.2026): the audio side of the main NDI output's 5 s audit line.
 *
 * A newly connected receiver of '2ME PGM' sometimes got video but 0 audio frames. ndi_output_rawaudio
 * sends every audio callback and never gates on the connection count, so the next case must show
 * whether obs was sending in that window: the audio frames sent (cumulative, like the video
 * counters), the slowest send_send_audio_v3 and the longest gap between audio callbacks (both per
 * window), and the receiver count the SDK reported last.
 *
 * The audio thread writes (ndi_out_audio_note); the video thread's audit line reads and resets the
 * window maxima (ndi_out_audio_words). The shared words are libobs atomics; `last_start_ns` belongs
 * to the audio thread alone. */
#pragma once

#include <util/threading.h>

#include <limits.h>
#include <stdint.h>
#include <stdio.h>

#define NDI_OUT_AUDIO_WORDS_LEN 160

struct ndi_out_audio_audit {
	volatile long sent;
	volatile long send_max_us;
	volatile long gap_max_us;
	uint64_t last_start_ns;
};

static inline void ndi_out_audio_audit_init(struct ndi_out_audio_audit *a)
{
	os_atomic_set_long(&a->sent, 0);
	os_atomic_set_long(&a->send_max_us, 0);
	os_atomic_set_long(&a->gap_max_us, 0);
	a->last_start_ns = 0;
}

static inline void ndi_out_audio_max(volatile long *slot, long v)
{
	long cur = os_atomic_load_long(slot);
	while (v > cur && !os_atomic_compare_swap_long(slot, cur, v))
		cur = os_atomic_load_long(slot);
}

/* ns -> us, capped at LONG_MAX (a 32-bit long on Windows holds ~35 min of us) */
static inline long ndi_out_audio_us(uint64_t ns)
{
	const uint64_t us = ns / 1000ULL;
	return us > (uint64_t)LONG_MAX ? LONG_MAX : (long)us;
}

/* one audio callback: the send call's start and end (a monotonic ns clock) */
static inline void ndi_out_audio_note(struct ndi_out_audio_audit *a, uint64_t start_ns, uint64_t end_ns)
{
	os_atomic_inc_long(&a->sent);
	if (end_ns > start_ns)
		ndi_out_audio_max(&a->send_max_us, ndi_out_audio_us(end_ns - start_ns));
	if (a->last_start_ns && start_ns > a->last_start_ns)
		ndi_out_audio_max(&a->gap_max_us, ndi_out_audio_us(start_ns - a->last_start_ns));
	a->last_start_ns = start_ns;
}

/* the line's audio words (leading space), the window maxima taken and reset; 0 and an empty out when
 * out is too small */
static inline int ndi_out_audio_words(struct ndi_out_audio_audit *a, int connections, char *out, size_t len)
{
	const long send_max_us = os_atomic_exchange_long(&a->send_max_us, 0);
	const long gap_max_us = os_atomic_exchange_long(&a->gap_max_us, 0);
	const int n = snprintf(out, len, " audio_sent=%ld audio_send_max_ms=%.3f audio_gap_max_ms=%.1f connections=%d",
			       os_atomic_load_long(&a->sent), (double)send_max_us / 1000.0,
			       (double)gap_max_us / 1000.0, connections);
	if (n < 0 || (size_t)n >= len) {
		if (len)
			out[0] = 0;
		return 0;
	}
	return n;
}
