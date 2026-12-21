/* camera-box issue 1387 slice 3: the pure decisions of the JPEG XS program output (jxs-output.cpp).
 *
 * C, header-only, no OBS or library calls: tests/distroav_jxs_output_1387.rs includes this very
 * file into a truth-table program and runs it under `cargo test` (CI is otherwise the first
 * compiler of the plugin). */
#pragma once

#include <stdbool.h>
#include <stdint.h>
#include <string.h>

/* The program's stream id on the wire: outside the CAM<N> range of the camboxes, so the stream
 * side's source can take it by id. */
#define CB_JXS_OUT_STREAM_ID_DEFAULT 100u
/* The highest bpp the wire carries (camera_box::jxs_send::MAX_BPP). */
#define CB_JXS_OUT_MAX_BPP 12
#define CB_JXS_OUT_STATUS_PREFIX "jxs send: fps="

/* The stream id setting: 1..255, anything else the default. */
static inline uint8_t cb_jxs_out_stream_id(long long v)
{
	return (v >= 1 && v <= 255) ? (uint8_t)v : (uint8_t)CB_JXS_OUT_STREAM_ID_DEFAULT;
}

/* A bpp bound setting: 0 = the sender's default, 1..12, anything else 0. */
static inline uint8_t cb_jxs_out_bpp(long long v)
{
	return (v >= 0 && v <= CB_JXS_OUT_MAX_BPP) ? (uint8_t)v : 0;
}

/* The send pacing default: 0 = AUTOMATIC (send ABI 3, issue 1387, owner 29.10.2026: no number
 * that a network reconfiguration silently breaks). The sender paces to 90 % of the receiver's link
 * from its report when that link is slower than strih's own (stream-snv's 1 GbE port -> 900, the
 * value the 23:35 live run proved with 0 lost slices; a 2.5 GbE PP receiver -> 2250), at line rate
 * when it is as fast. A value above 0 is a fixed override. */
#define CB_JXS_OUT_PACE_MBPS_DEFAULT 0
/* The sender's bounds (camera_box::jxs_link::pace::PACE_MBPS_MIN / _MAX); 0 = automatic. */
#define CB_JXS_OUT_PACE_MBPS_MIN 100
#define CB_JXS_OUT_PACE_MBPS_MAX 100000

/* The pace setting: 0 (or below) = automatic, else clamped into the sender's bounds, so a setting
 * never makes the start fail. */
static inline uint32_t cb_jxs_out_pace_mbps(long long v)
{
	if (v <= 0)
		return 0;
	if (v < CB_JXS_OUT_PACE_MBPS_MIN)
		return CB_JXS_OUT_PACE_MBPS_MIN;
	if (v > CB_JXS_OUT_PACE_MBPS_MAX)
		return CB_JXS_OUT_PACE_MBPS_MAX;
	return (uint32_t)v;
}

/* ---- obs#120 (vstack#38, send ABI 4): the resend reserve ----
 *
 * resend_hold_ms = the receiver's hold (its jxs_hold_ms, the same value), 0 = off (the default:
 * the sender keeps no history and ignores every request); resend_cap = the most datagrams resent
 * for one frame, 0 = the library's 64. Clamped into the library's bounds, so a setting never makes
 * the start fail. obs#163 (vstack#117, v1.9.20): resend_hold_ms also sizes the sender's pictures,
 * as many as whole frame intervals fit in it, 3 to 8 (800 ms = 8), so a CPU shortage of ~100 ms in
 * OBS costs latency inside the receiver's reserve instead of dropped_busy frames. */
#define CB_JXS_OUT_RESEND_HOLD_MS_MAX 1000
#define CB_JXS_OUT_RESEND_CAP_MAX 4096

static inline uint16_t cb_jxs_out_resend_hold_ms(long long v)
{
	if (v <= 0)
		return 0;
	return (uint16_t)(v > CB_JXS_OUT_RESEND_HOLD_MS_MAX ? CB_JXS_OUT_RESEND_HOLD_MS_MAX : v);
}

static inline uint16_t cb_jxs_out_resend_cap(long long v)
{
	if (v <= 0)
		return 0;
	return (uint16_t)(v > CB_JXS_OUT_RESEND_CAP_MAX ? CB_JXS_OUT_RESEND_CAP_MAX : v);
}

/* ---- obs#124 (vstack#45, send ABI 5): the sender threads' scheduling ----
 *
 * send_slice_100us = jxs-send's EEVDF slice in 0.1 ms (0 = the kernel's own, 1..255), used only
 * while jxs-send is not SCHED_FIFO; send_fifo_prio = SCHED_FIFO for the sender threads (0 =
 * SCHED_OTHER, 1..89, below the capture's 90); send_nice = jxs-send's nice (0 = unchanged,
 * -20..19). All three default to 0 (as before); camera-box sets the values. The library fails the
 * open on a priority over 89 or a nice outside -20..19, so these clamp into its bounds and a setting
 * never makes the start fail. A refused priority or nice (no RLIMIT_RTPRIO / RLIMIT_NICE) is only
 * the library's WARN. */
#define CB_JXS_OUT_SEND_SLICE_100US_MAX 255
#define CB_JXS_OUT_SEND_FIFO_PRIO_MAX 89
#define CB_JXS_OUT_SEND_NICE_MIN (-20)
#define CB_JXS_OUT_SEND_NICE_MAX 19

static inline uint8_t cb_jxs_out_send_slice_100us(long long v)
{
	if (v <= 0)
		return 0;
	return (uint8_t)(v > CB_JXS_OUT_SEND_SLICE_100US_MAX ? CB_JXS_OUT_SEND_SLICE_100US_MAX : v);
}

static inline uint8_t cb_jxs_out_send_fifo_prio(long long v)
{
	if (v <= 0)
		return 0;
	return (uint8_t)(v > CB_JXS_OUT_SEND_FIFO_PRIO_MAX ? CB_JXS_OUT_SEND_FIFO_PRIO_MAX : v);
}

static inline int8_t cb_jxs_out_send_nice(long long v)
{
	if (v < CB_JXS_OUT_SEND_NICE_MIN)
		return (int8_t)CB_JXS_OUT_SEND_NICE_MIN;
	if (v > CB_JXS_OUT_SEND_NICE_MAX)
		return (int8_t)CB_JXS_OUT_SEND_NICE_MAX;
	return (int8_t)v;
}

/* obs#163: encoder_nice = the nice jxs_output_start gives the thread that opens the sender, so the
 * threads the library starts from that call (jxs-open, jxs-feed, jxs-send, and the encoder's jxe-*
 * that jxs-feed and jxs-open create) inherit it; jxs-send's own send_nice still applies over it, and
 * send_nice 0 now leaves jxs-send at this value. -5 unless set
 * (the boxes' RLIMIT_NICE floor, as the receivers' jxs_nice), 0 = unchanged, clamped like
 * send_nice. Since v0.4.92 the graphics and Dante threads run at -5 too, and these threads at 0
 * waited behind them: the first coded slice came 27-48 ms late and the program dropped frames. */
#define CB_JXS_OUT_ENCODER_NICE_DEFAULT (-5)

static inline int8_t cb_jxs_out_encoder_nice(long long v)
{
	return cb_jxs_out_send_nice(v);
}

/* The resend and pace counters are not in cbjxs_send_stats (v0.1.25): only the sender's own status
 * line carries them, `... fec_repaired=N slot_fills=N enc_threads=N slow_wait_ms=X slow_coded_ms=X
 * slow_enc_cpu_ms=X slow_send_minflt/majflt/nivcsw=a/b/c slow_wholeproc_minflt/majflt/nivcsw=a/b/c
 * probe_us_avg/max=X/Y resend_requests=N resent=N resend_missed=N resend_capped=N resend_fails=N
 * pace_credit_sends=N pace_restarts=N pace_late_us_max=N pace_train_bytes_max=N datagram=N jumbo=on
 * jumbo_ups=N jumbo_downs=N jumbo_down=- probes=N/N rx_slices_lost=N rx_bpp_cap=N rx_late=N
 * encode_load=N (issue 1387)` (the resend and pace words read `-` while off). The output drops that line (cb_jxs_out_forward_line) and logs its own, so the
 * forwarder keeps the sender's words for it: from `resend_requests=` up to the ` (issue` tail (or the
 * line's end), so a sender-only word vstack adds after resend_fails rides along too (obs#140: the
 * pace words, vstack#37). obs#163: from `slot_fills=` when it comes before `resend_requests=`, so
 * the slowest frame of the window (vstack#35) rides along too: `slow_wait_ms` = hand-off to submit
 * (the wait for the feeder), `slow_coded_ms` = submit to coded, `slow_enc_cpu_ms` = the encoder
 * pool's CPU in that time, including its work on the neighbouring frames in flight (far below
 * coded_ms HINTS that the pool did not run; a stage waiting on another inside the codec looks the
 * same), `slow_send_*` = the packet thread's faults and involuntary switches, `slow_wholeproc_*` =
 * the whole OBS process's (UI, sources, NDI), never the encoder alone. False (out untouched) for a line without a whole resend_* run up to a non-empty
 * resend_fails value, a ` (issue` between the start and that value, or an out too small to hold the
 * words whole (v1.9.19's 27 words, slot_fills to encode_load, take at most 999 bytes of the 1024:
 * every field at its type's maximum as vstack formats it; then the words stay the last window's). */
#define CB_JXS_OUT_RESEND_WORDS_LEN 1024
#define CB_JXS_OUT_RESEND_WORDS_NONE                                                                           \
	"slot_fills=- enc_threads=- slow_wait_ms=- slow_coded_ms=- slow_enc_cpu_ms=-"                          \
	" slow_send_minflt/majflt/nivcsw=-/-/- slow_wholeproc_minflt/majflt/nivcsw=-/-/- probe_us_avg/max=-/-" \
	" resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=-"                           \
	" pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=-"                       \
	" datagram=- jumbo=- jumbo_ups=- jumbo_downs=- jumbo_down=- probes=-"                                  \
	" rx_slices_lost=- rx_bpp_cap=- rx_late=- encode_load=-"

static inline bool cb_jxs_out_resend_words(const char *line, char *out, size_t len)
{
	if (!line || !out || len == 0)
		return false;
	const char *start = strstr(line, " resend_requests=");
	if (!start)
		return false;
	const char *slow = strstr(line, " slot_fills=");
	if (slow && slow < start)
		start = slow; /* obs#163: the slowest frame's words, just before the resend run */
	start++;
	const char *fails = strstr(start, " resend_fails=");
	if (!fails)
		return false;
	const char *value = fails + strlen(" resend_fails=");
	if (*value == ' ' || *value == '\0')
		return false;
	const char *end = strstr(start, " (issue");
	if (end && end < value)
		return false; /* a tail inside the resend run: not the sender's line shape */
	if (!end)
		end = value + strlen(value);
	while (end > value && end[-1] == ' ')
		end--;
	const size_t n = (size_t)(end - start);
	if (n + 1 > len)
		return false;
	memcpy(out, start, n);
	out[n] = '\0';
	return true;
}

/* The status line's word for cbjxs_send_stats.pace_source (CBJXS_SEND_PACE_*; the Rust
 * PaceSource tokens). */
static inline const char *cb_jxs_out_pace_source(uint32_t code)
{
	switch (code) {
	case 0:
		return "line-rate";
	case 1:
		return "fixed";
	case 2:
		return "receiver-link";
	case 3:
		return "start-spread";
	case 4:
		return "congestion";
	case 5: /* vstack#18 (v0.1.12), #23 (v0.1.15): a slower receiver, each frame over 80 % of its interval */
		return "frame-spread";
	default:
		return "unknown";
	}
}

/* The status line's word for cbjxs_send_stats.path_state (CBJXS_SEND_PATH_*; the Rust PathState
 * tokens). */
static inline const char *cb_jxs_out_path_state(uint32_t code)
{
	switch (code) {
	case 0:
		return "unknown";
	case 1:
		return "clean";
	case 2:
		return "hold";
	case 3:
		return "overuse";
	default:
		return "?";
	}
}

/* The canvas frame rate the sender is told (it sends every frame at 30 or below, the 30 fps grid
 * frames above), rounded; a non-positive or absurd rate is 0 (the open refuses nothing for it,
 * the sender then sends every frame). */
static inline uint32_t cb_jxs_out_fps(double fps)
{
	if (!(fps > 0.0) || fps > 1000.0)
		return 0;
	return (uint32_t)(fps + 0.5);
}

/* Whether a frame's stamp may go: never the stamp just sent. The stamp is the frame's own render
 * tick (genlock_emit_timecode_100ns, the NDI output's function, issue 1367), so a repeat can only
 * come from a frame whose tick maps into an already-sent slot (a clamp to the send floor, a wall
 * step); the receiver would drop the second as a duplicate, unseen by the sender. A stamp BEHIND the last
 * one goes: that is a wall-clock step back (the nightly dantesync date step), which the receiver
 * resyncs on; holding frames until the clock passes the old stamp would cost up to ~200 ms of
 * program. 0 = none sent. */
static inline bool cb_jxs_out_stamp_fresh(int64_t last_sent_100ns, int64_t stamp_100ns)
{
	return last_sent_100ns == 0 || stamp_100ns != last_sent_100ns;
}

/* The receiving source shows the program as BT.709 limited range (jxs-source.cpp): the output
 * starts only on a canvas that is that (the strih profile pins 709 / Partial). `cs_709` /
 * `range_partial` are the caller's reads of the canvas (an sRGB canvas counts as 709, its YUV
 * conversion uses the 709 matrix; a default range counts as partial). */
static inline bool cb_jxs_out_colour_ok(bool cs_709, bool range_partial)
{
	return cs_709 && range_partial;
}

/* Whether a line the sender logs goes on to the OBS log: everything but the sender's own 5 s
 * status line, which the output logs itself, named, from the same window (its counters plus the
 * output's own). */
static inline bool cb_jxs_out_forward_line(const char *message)
{
	if (!message)
		return false;
	return strncmp(message, CB_JXS_OUT_STATUS_PREFIX, strlen(CB_JXS_OUT_STATUS_PREFIX)) != 0;
}

/* ---- camera-box#1387 (strih-snv reboot 4.11.2026): the start retry ----
 *
 * OBS started before the network: the sender's connect failed ("Network is unreachable"), the
 * output logged "did not start" once and stayed off for good. The output's supervisor thread now
 * looks twice a second and starts a WANTED output (a start was asked: jxs-output.json enabled=true,
 * or obs-websocket StartOutput; a stop clears it) that is not active, 2 s after its last failed try.
 * A start error is logged once per outage (its text changes or it follows a success). */

#define CB_JXS_OUT_RETRY_NS 2000000000ULL
#define CB_JXS_OUT_ERROR_LEN 256

struct cb_jxs_out_retry {
	uint32_t fails;   /* failed starts since the last success */
	uint64_t next_ns; /* the earliest next try (0 = at once) */
};

/* Whether the supervisor starts the output now. */
static inline bool cb_jxs_out_retry_due(const struct cb_jxs_out_retry *r, bool wanted, bool active,
					uint64_t now_ns)
{
	return wanted && !active && now_ns >= r->next_ns;
}

/* One start's outcome at `now_ns`: a success resets, a failure schedules the next try 2 s on. */
static inline void cb_jxs_out_retry_note(struct cb_jxs_out_retry *r, bool ok, uint64_t now_ns)
{
	if (ok) {
		r->fails = 0;
		r->next_ns = 0;
	} else {
		r->fails++;
		r->next_ns = now_ns + CB_JXS_OUT_RETRY_NS;
	}
}

/* Whether a start error is logged: only when its text differs from the last one logged (`last`,
 * `len` bytes, kept truncated). */
static inline bool cb_jxs_out_error_new(char *last, size_t len, const char *err)
{
	if (!last || len == 0)
		return true;
	if (!err)
		err = "";
	/* `last` holds at most len - 1 bytes of the logged error: equal there = the same error */
	if (strncmp(last, err, len - 1) == 0)
		return false;
	strncpy(last, err, len - 1);
	last[len - 1] = '\0';
	return true;
}

/* A success: the next outage's first error is logged again. */
static inline void cb_jxs_out_error_clear(char *last)
{
	if (last)
		last[0] = '\0';
}

/* ---- camera-box#1387: a LIVE sender that died ----
 *
 * vstack's sender never stops on a send error, but it can die: a panic inside the library poisons
 * it (every frame -2); a panicked send thread hands out no status window at all (only it drains
 * the stats), which cb_jxs_out_stats_stale catches; a dead feeder sends nothing while the send
 * thread still reports, which cb_jxs_out_window_dead catches. That last shows as frames handed to the sender (taken, or dropped busy by the sender's own
 * count -- an off-grid frame is neither, so a canvas off the 30 fps grid is no death; a refused frame or a
 * duplicate stamp is not counted, so a failure every frame repeats is no restart loop) and none
 * sent whole. A send error does NOT: vstack counts a frame with failed sends as sent whole
 * (send_errors only), so a receiver that is off is no death -- and neither is a source-IP change
 * (the connected socket keeps its old source); strih runs a static IP. The output then restarts
 * its sender (stop + the 2 s start retry). */

#define CB_JXS_OUT_DEAD_WINDOWS 2U
/* No new 5 s status window for this long while frames are offered: the sender's threads are gone. */
#define CB_JXS_OUT_STATS_STALE_NS 15000000000ULL

/* One status window: `handed` frames handed to the sender (taken + its dropped_busy), `frames_sent` sent
 * whole by it, `poisoned` = a frame came back -2. True = restart the sender. `dead_windows`
 * counts the windows in a row with frames handed and none sent. */
static inline bool cb_jxs_out_window_dead(uint32_t *dead_windows, uint64_t handed, uint64_t frames_sent,
					  bool poisoned)
{
	if (poisoned)
		return true;
	if (handed == 0 || frames_sent > 0) {
		*dead_windows = 0;
		return false;
	}
	return ++*dead_windows >= CB_JXS_OUT_DEAD_WINDOWS;
}

/* True = the sender has handed out no status window for CB_JXS_OUT_STATS_STALE_NS while frames
 * were handed to it (its threads are gone, so no window can show the death). */
static inline bool cb_jxs_out_stats_stale(uint64_t last_window_ns, uint64_t now_ns, uint64_t handed)
{
	return handed > 0 && last_window_ns > 0 && now_ns >= last_window_ns + CB_JXS_OUT_STATS_STALE_NS;
}

/* The supervisor's own restart of a dead sender: the next start 2 s on, no failed try counted. */
static inline void cb_jxs_out_retry_restart(struct cb_jxs_out_retry *r, uint64_t now_ns)
{
	r->next_ns = now_ns + CB_JXS_OUT_RETRY_NS;
}
