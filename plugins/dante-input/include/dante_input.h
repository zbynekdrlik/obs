/* The C ABI of dante-input-ffi (plugins/dante-input/ffi): one dlink device (dstack) per process,
 * RX only, its blocks handed to a callback as float planes (obs#1, camera-box#1485). */
#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct dante_input;

/* planes[c] holds `frames` samples of channel c, -1.0 to 1.0. Runs on the device's OBS feeder thread.
 * timestamp_ns is the first frame's play time on OBS's clock (os_gettime_ns): dlink's per-block play
 * time plus the frames before it in the block (dstack#295); 0 while the device has no media clock
 * (obs#53). */
typedef void (*dante_input_audio_cb)(void *opaque, const float *const *planes, uint32_t channels, uint32_t frames,
				     uint64_t timestamp_ns);
/* level is OBS's (LOG_ERROR 100, LOG_WARNING 200, LOG_INFO 300). */
typedef void (*dante_input_log_cb)(int level, const char *msg);

/* Routes the device's log lines to `cb`. The first call counts. */
void dante_input_set_log(dante_input_log_cb cb);

/* Starts the device of the TOML config at `path` for OBS running at `obs_rate` Hz (0: unknown).
 * The blocks come at obs_rate unless the config sets sample_rate; a network_rate twice it runs the
 * device at the network's rate with dlink's 2:1 step. NULL on failure, the reason in `err`. */
struct dante_input *dante_input_start(const char *path, uint32_t obs_rate, dante_input_audio_cb cb, void *opaque,
				      char *err, size_t err_len);

/* The blocks' sample rate, Hz (OBS's rate unless the config sets one). */
uint32_t dante_input_sample_rate(const struct dante_input *d);

/* The RX channels per block. */
uint32_t dante_input_channels(const struct dante_input *d);

/* The OBS audio track (from 1) whose mix the plugin hands over: the TX's, track 1 without TX
 * (obs#41, obs#223). */
uint32_t dante_input_mix_track(const struct dante_input *d);

/* The rate, Hz, to hand dante_input_mix_push the mix at. */
uint32_t dante_input_mix_rate(const struct dante_input *d);

/* Hands over `frames` frames of the mix, for its level and the TX, as `channels` float planes (left, right; one plane counts
 * as both). OBS's audio thread only, at dante_input_mix_rate. */
void dante_input_mix_push(const struct dante_input *d, const float *const *planes, uint32_t channels,
			 uint32_t frames);

/* obs#94 (camera-box#1527): the OBS mix's counts for the dante-input sources, each the worst of the
 * sources alive now: *short_ticks = the ticks a source sat out (its buffer short of the tick: late_to_mix),
 * *mixed_late = the mix guard's re-anchors of a source behind the window (mixed_late). The device's status
 * thread calls it once a status line. */
typedef void (*dante_input_mix_probe_cb)(void *opaque, uint64_t *short_ticks, uint64_t *mixed_late);

/* Hands the device the mix probe; a NULL cb clears it. cb and opaque stay valid until dante_input_stop
 * returns. */
void dante_input_set_mix_probe(const struct dante_input *d, dante_input_mix_probe_cb cb, void *opaque);

/* Stops the device; no callback runs after this returns. */
void dante_input_stop(struct dante_input *d);

#ifdef __cplusplus
}
#endif
