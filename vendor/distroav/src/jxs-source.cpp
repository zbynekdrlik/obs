/******************************************************************************
	camera-box issue 1387 slice 2: the JPEG XS receiving source on the strih OBS.

	A cambox sends its camera at ~2x the NDI bitrate as JPEG XS over its own UDP link (the
	`CAMERA_BOX_JXS_TARGET` sender, 30 fps on the strih grid). This source receives it through
	jxs/recv-ffi -- the SAME Rust receive loop jxs-recv-probe runs (reassembly, slice-wise SVT
	decode, concealment, and the 32-byte receiver report back to the cambox, on which its automatic
	bpp climbs) -- and hands each decoded frame to libobs exactly like the NDI source hands an NDI
	frame: obs_source_output_video with timestamp = the sender's genlock timecode x 100 (epoch
	nanoseconds), so genlock_is_wallclock_ts engages the genlock FIFO and the per-second grid, and
	libobs writes this input's own `genlock-fifo audit '<name>'` line.

	It sits BESIDE the camera's NDI input (owner decision: NDI stays). Built only where the strih
	Linux build sets CAMERA_BOX_JXS_SOURCE (linux-genlock.yml, the strih variant); every other
	DistroAV build compiles it out (the receiver is Linux-only, the Windows strih is retired).

	Threads: the receiver thread owns the receiver (open / next frame / stats / close). update()
	only stores the settings and bumps a generation counter (it runs on the graphics thread for
	an async video source: never block there, the issue 1320 lesson); destroy() stops and joins
	the thread, which waits at most one 100 ms poll plus one decode, plus the cbjxs_close join of
	vstack's own `jxs-recv` thread (since vstack v1.9.6: one eventfd wake and at most one
	receiver step).
******************************************************************************/

#include <obs-module.h>
#include <util/platform.h>
#include <util/threading.h>

#include <atomic>
#include <cerrno>
#include <cinttypes>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <dlfcn.h>
#include <sys/resource.h>

#include "plugin-support.h"
#include "camera_box_jxs.h"
#include "jxs-source-decide.h"
#include "jxs-state-table.h"

#define JXS_SOURCE_ID "camera_box_jxs_source"

#define PROP_JXS_PORT "jxs_port"
#define PROP_JXS_CAMERA "jxs_camera"
#define PROP_JXS_MAX_BPP "jxs_max_bpp"
/* obs#100: the decoder threads' cpulist ("" = the source thread's cores) */
#define PROP_JXS_DECODER_CORES "jxs_decoder_cores"
/* obs#120 (vstack#38, ABI 7): the hold for the sender's resends, ms (0 = off) */
#define PROP_JXS_HOLD_MS "jxs_hold_ms"
#define PROP_JXS_NICE "jxs_nice" /* obs#164: the source thread's nice; 0 = unchanged */
#define PROP_JXS_SENDER "jxs_sender" /* obs#134: the one IPv4 sender taken; "" = anyone */
/* issue 1387 (owner 1.11.2026): the "Kamera" list, which camera this input shows (a view of the
 * jxs_port + jxs_camera pair, which is all the receiver reads) */
#define PROP_JXS_PICK "jxs_pick"
/* the box's declared JPEG XS inputs, rendered by setup-strih step 6 from the box facts
 * (scripts/lib/strih-jxs-provision.sh); scripts/obs_jxs_inputs.py reads the same file */
#define JXS_SEED_MANIFEST "/opt/camera-box/jxs-seed.json"
/* the genlock whitelist keys of ndi-source.cpp that apply to this source, the measurement burn
 * included (live 31.10.2026: the burn sweeps -- obs_burn_filter.py BURN_INPUT_KINDS, the EVENT
 * contract, the leak guards -- enumerate this input kind too, so a burn here is never invisible) */
#define PROP_GENLOCK_FIFO "genlock_fifo"
#define PROP_GENLOCK_LATENCY_MS_SRC "genlock_latency_ms_src"
#define PROP_BURN "genlock_burn"
/* issue 1387: the fixed grid release of the NDI cameras for this 30 fps (N == 1) input, default ON
 * (a camera); OFF keeps the N==1 conveyor, e.g. the deep stream program input */
#define PROP_GENLOCK_GRID "genlock_grid"

/* How long one receiver poll waits (bounds the stop latency). */
#define JXS_POLL_MS 100u
/* A failed open is retried after this long. */
#define JXS_REOPEN_DELAY_NS 1000000000ULL

/* The genlock exports, resolved at runtime by name like ndi-source.cpp does (a stock OBS without
 * them leaves the source a plain async source with a loud warning, never a load failure). */
static void *jxs_resolve(const char *name)
{
	void *fn = dlsym(RTLD_DEFAULT, name);
	if (!fn)
		obs_log(LOG_WARNING, "jxs-source: %s not exported by this OBS build -- inert (stock OBS?) (issue 1387)",
			name);
	return fn;
}

typedef void (*jxs_set_bool_fn)(obs_source_t *, bool);
typedef void (*jxs_set_u32_fn)(obs_source_t *, uint32_t);

struct jxs_genlock_api {
	jxs_set_bool_fn set_fifo;
	jxs_set_u32_fn set_latency_ms;
	jxs_set_bool_fn set_connected;
	jxs_set_bool_fn set_burn;
	jxs_set_bool_fn set_grid;
};

static const jxs_genlock_api &jxs_genlock()
{
	static const jxs_genlock_api api = {
		(jxs_set_bool_fn)jxs_resolve("obs_source_set_genlock_fifo"),
		(jxs_set_u32_fn)jxs_resolve("obs_source_set_genlock_latency_ms"),
		(jxs_set_bool_fn)jxs_resolve("obs_source_set_genlock_connected"),
		(jxs_set_bool_fn)jxs_resolve("obs_source_set_genlock_burn"),
		(jxs_set_bool_fn)jxs_resolve("obs_source_set_genlock_grid"),
	};
	return api;
}

struct jxs_source {
	obs_source_t *source = nullptr;
	std::thread thread;
	std::atomic<bool> running{false};
	std::mutex config_mutex;
	cb_jxs_config config = {CB_JXS_PORT_DEFAULT, 0, 0, CB_JXS_LATENCY_MS_MIN, {0}, 0};
	std::atomic<uint64_t> config_gen{0};
	/* obs#134 (vstack#47): the jxs_sender setting, under config_mutex; "" = anyone */
	char sender[CB_JXS_SENDER_MAX] = "";
	int nice = CB_JXS_NICE_DEFAULT; /* obs#164: the jxs_nice setting, under config_mutex */
};


/* sender (CB_JXS_SENDER_MAX bytes) and nice, both may be NULL: the jxs_sender and jxs_nice settings,
 * read under the same lock */
static cb_jxs_config jxs_read_config(jxs_source *s, uint64_t *gen, char *sender = nullptr, int *nice = nullptr)
{
	std::lock_guard<std::mutex> lock(s->config_mutex);
	*gen = s->config_gen.load();
	if (sender)
		memcpy(sender, s->sender, CB_JXS_SENDER_MAX);
	if (nice)
		*nice = s->nice;
	return s->config;
}

static void jxs_set_connected(jxs_source *s, bool connected)
{
	if (auto fn = jxs_genlock().set_connected)
		fn(s->source, connected);
}

/* The libobs format of a decoded frame's sampling (ABI 2): a cambox sends 4:2:2, the strih
 * program 4:2:0 (issue 1387 slice 3); anything else is never handed to libobs. */
static enum video_format jxs_video_format(uint8_t chroma)
{
	switch (chroma) {
	case CBJXS_CHROMA_420:
		return VIDEO_FORMAT_I420;
	case CBJXS_CHROMA_422:
		return VIDEO_FORMAT_I422;
	case CBJXS_CHROMA_444:
		return VIDEO_FORMAT_I444;
	default:
		return VIDEO_FORMAT_NONE;
	}
}

/* Hand one decoded frame to libobs: planar in its own sampling (I420 / I422 / I444), BT.709
 * limited range, stamped with the sender's genlock timecode in epoch nanoseconds. libobs copies
 * the planes before it returns. */
static void jxs_output_frame(jxs_source *s, const cbjxs_frame &f)
{
	const enum video_format format = jxs_video_format(f.chroma);
	if (format == VIDEO_FORMAT_NONE)
		return;
	obs_source_frame frame = {};
	frame.format = format;
	frame.width = f.width;
	frame.height = f.height;
	frame.data[0] = const_cast<uint8_t *>(f.y);
	frame.data[1] = const_cast<uint8_t *>(f.u);
	frame.data[2] = const_cast<uint8_t *>(f.v);
	frame.linesize[0] = f.y_stride;
	frame.linesize[1] = f.uv_stride;
	frame.linesize[2] = f.uv_stride;
	frame.timestamp = cb_jxs_timestamp_ns(f.timecode_100ns);
	frame.full_range = false;
	video_format_get_parameters_for_format(VIDEO_CS_709, VIDEO_RANGE_PARTIAL, format,
					       frame.color_matrix, frame.color_range_min, frame.color_range_max);
	obs_source_output_video(s->source, &frame);
}

/* obs#164 (vstack#97): the calling thread's nice (on Linux it is per thread). Set before cbjxs_open:
 * the library's jxs-recv and decoder (jxd-*) threads start from this thread and inherit it. A
 * refusal (no RLIMIT_NICE) is named, returns false, and the source runs on with the nice it has. */
static bool jxs_apply_nice(jxs_source *s, int nice)
{
	if (setpriority(PRIO_PROCESS, 0, nice) == 0) {
		obs_log(LOG_INFO, "jxs-source '%s': receive and decoder threads at nice %d (obs#164)",
			obs_source_get_name(s->source), nice);
		return true;
	}
	obs_log(LOG_WARNING, "jxs-source '%s': nice %d refused: %s -- the threads keep their nice (obs#164)",
		obs_source_get_name(s->source), nice, strerror(errno));
	return false;
}

/* obs#100 (vstack#30, ABI 6): right after cbjxs_open, put this source's decoder threads (jxd-*) on its
 * cpulist; "" leaves them on the source thread's cores (no call). A list the library refuses (-2) is
 * named once and the source runs on as before: never a failed open. */
static void jxs_apply_decoder_cores(jxs_source *s, cbjxs_receiver *rx, const cb_jxs_config &cfg)
{
	if (!cb_jxs_decoder_cores_wanted(&cfg))
		return;
	const int r = cbjxs_set_decoder_cores(rx, cfg.decoder_cores);
	if (r == 0) {
		obs_log(LOG_INFO, "jxs-source '%s': decoder threads on cores %s (vstack#30, obs#100)",
			obs_source_get_name(s->source), cfg.decoder_cores);
		return;
	}
	char e[256] = "";
	cbjxs_take_error(rx, e, sizeof e);
	obs_log(LOG_WARNING,
		"jxs-source '%s': decoder cores \"%s\" refused (%d): %s -- the decoder runs on the source thread's cores (obs#100)",
		obs_source_get_name(s->source), cfg.decoder_cores, r, e);
}

/* obs#120 (vstack#38, ABI 7): right after cbjxs_open, before the first datagram, hold each frame up
 * to the source's jxs_hold_ms for the sender's resends; 0 = no call (the library's default: no
 * hold). A refusal is named and the source runs on without the hold: never a failed open. */
static void jxs_apply_hold(jxs_source *s, cbjxs_receiver *rx, const cb_jxs_config &cfg)
{
	if (cfg.hold_ms == 0)
		return;
	const int r = cbjxs_set_hold_ms(rx, cfg.hold_ms);
	if (r == 0) {
		obs_log(LOG_INFO,
			"jxs-source '%s': hold %u ms for the sender's resends (its resend_hold_ms must match) (vstack#38, obs#120)",
			obs_source_get_name(s->source), (unsigned)cfg.hold_ms);
		return;
	}
	char e[256] = "";
	cbjxs_take_error(rx, e, sizeof e);
	obs_log(LOG_WARNING,
		"jxs-source '%s': hold %u ms refused (%d): %s -- every gap is concealed at once (obs#120)",
		obs_source_get_name(s->source), (unsigned)cfg.hold_ms, r, e);
}

/* obs#134 (vstack#47, ABI 8): take datagrams only from the source's jxs_sender ("" = anyone).
 * `applied` (CB_JXS_SENDER_MAX bytes) is the last sender the library accepted for this source; it
 * follows every accepted call. At the open, anyone is the library's default, so no call. On the
 * open receiver a change is set at once (no reopen: the call is valid at any time). A refused
 * address never widens the filter: the open receiver keeps `applied` (the library leaves its
 * setting unchanged), and a fresh receiver gets `applied` set again. -2 also means a receiver a
 * panic made unusable; the next cbjxs_next_frame then reopens it. */
static void jxs_apply_sender(jxs_source *s, cbjxs_receiver *rx, const char *want, char *applied, bool at_open)
{
	if (at_open && want[0] == '\0') {
		applied[0] = '\0';
		return;
	}
	const int r = cbjxs_set_sender(rx, want[0] ? want : nullptr);
	if (r == 0) {
		snprintf(applied, CB_JXS_SENDER_MAX, "%s", want);
		if (want[0])
			obs_log(LOG_INFO, "jxs-source '%s': takes datagrams only from %s (vstack#47, obs#134)",
				obs_source_get_name(s->source), want);
		else
			obs_log(LOG_INFO, "jxs-source '%s': takes datagrams from any sender (vstack#47, obs#134)",
				obs_source_get_name(s->source));
		return;
	}
	char e[256] = "";
	cbjxs_take_error(rx, e, sizeof e);
	/* a fresh receiver takes anyone: set the last accepted sender again. If that fails too, the
	 * receiver is unusable (only a panic refuses a valid address): it takes nothing, the next
	 * cbjxs_next_frame reopens it, and `applied` stays the target for that fresh receiver. */
	if (at_open && applied[0] && cbjxs_set_sender(rx, applied) != 0) {
		char e2[256] = "";
		cbjxs_take_error(rx, e2, sizeof e2);
		obs_log(LOG_WARNING,
			"jxs-source '%s': sender \"%s\" refused (%d): %s -- setting %s again failed too (%s): the receiver takes nothing until it reopens (obs#134)",
			obs_source_get_name(s->source), want, r, e, applied, e2);
		return;
	}
	if (applied[0])
		obs_log(LOG_WARNING,
			"jxs-source '%s': sender \"%s\" refused (%d): %s -- keeps taking datagrams only from %s (obs#134)",
			obs_source_get_name(s->source), want, r, e, applied);
	else
		obs_log(LOG_WARNING,
			"jxs-source '%s': sender \"%s\" refused (%d): %s -- keeps taking datagrams from any sender (obs#134)",
			obs_source_get_name(s->source), want, r, e);
}

/* This source's row in the JPEG XS state table (the frontend indicator, issue 1387): its name
 * (refreshed: a rename) and what it listens on; `why` names why it cannot listen (a UDP port binds
 * one input, so a second input picked onto the same camera stays black and says so here). */
static void jxs_state_entry(jxs_source *s, const cb_jxs_config &cfg, const char *why = nullptr)
{
	char detail[192];
	if (why)
		snprintf(detail, sizeof detail, "UDP %u, camera %u: cannot listen (%s)", (unsigned)cfg.port,
			 (unsigned)cfg.camera, why);
	else
		snprintf(detail, sizeof detail, "UDP %u, camera %u", (unsigned)cfg.port, (unsigned)cfg.camera);
	cb_jxs_state().set_entry(s, CB_JXS_STATE_INPUT, obs_source_get_name(s->source), detail);
}

/* The 5 s status line: this window's deltas of the receiver counters (also the window the state
 * table publishes). */
static void jxs_log_status(jxs_source *s, const cbjxs_stats &now, const cbjxs_stats &prev, double window_s,
			   uint32_t width, uint32_t height, uint64_t reopens, const cbjxs_hold_stats &hold,
			   const cbjxs_hold_stats &hold_prev)
{
	const uint64_t frames = now.frames - prev.frames;
	const uint64_t undecodable = now.undecodable_frames - prev.undecodable_frames;
	const uint32_t bpp_x100 = cb_jxs_bpp_x100(now.bytes - prev.bytes, frames + undecodable, width, height);
	obs_log(LOG_INFO,
		"jxs-source '%s': fps=%.2f frames=%" PRIu64 " lost_slices=%" PRIu64 " concealed=%" PRIu64
		" undecodable=%" PRIu64 " reopens=%" PRIu64 " decoder_reopens=%" PRIu64 " bpp=%u.%02u"
		" reports=%" PRIu64 " report_errors=%" PRIu64 " dropped_unread=%" PRIu64 " foreign=%" PRIu64
		" foreign_sender=%" PRIu64 " camera=%u link_mbps=%u jumbo_dgrams=%" PRIu64 " probes=%" PRIu64 " hold_ms=%u max_missing_dgrams=%u asked_datagrams=%" PRIu64
		" asked_slices=%" PRIu64 " asked_again=%" PRIu64 " recovered=%" PRIu64 " too_late=%" PRIu64
		" requests_sent=%" PRIu64 " frames_skipped=%" PRIu64
		" decoder_opens=%u fec_repaired=%" PRIu64 " (issue 1387)",
		obs_source_get_name(s->source), window_s > 0.0 ? (double)frames / window_s : 0.0, frames,
		now.lost_slices - prev.lost_slices, now.concealed_frames - prev.concealed_frames, undecodable,
		reopens, now.header_changes - prev.header_changes, bpp_x100 / 100u, bpp_x100 % 100u,
		now.reports_sent - prev.reports_sent, now.report_errors - prev.report_errors,
		now.dropped_unread - prev.dropped_unread, now.foreign - prev.foreign,
		/* obs#134 (vstack#47, ABI 8): datagrams from another address than jxs_sender */
		now.foreign_sender - prev.foreign_sender, (unsigned)now.camera_id,
		(unsigned)now.link_mbps,
		/* obs#143 (vstack#58, ABI 9): this window's datagrams longer than 1472 (the sender runs
		 * jumbo) and the sender's jumbo probes this receiver answered, next to the link speed */
		now.jumbo_dgrams - prev.jumbo_dgrams, now.probes - prev.probes,
		/* obs#120 (vstack#38, ABI 7): the hold's reserve, the most datagrams one frame missed this
		 * window (held or not), and this window's deltas of the hold's counters */
		(unsigned)hold.hold_ms, (unsigned)hold.max_missing_dgrams,
		hold.asked_datagrams - hold_prev.asked_datagrams, hold.asked_slices - hold_prev.asked_slices,
		hold.asked_again - hold_prev.asked_again, hold.recovered - hold_prev.recovered,
		hold.too_late - hold_prev.too_late, hold.requests_sent - hold_prev.requests_sent,
		hold.frames_skipped - hold_prev.frames_skipped,
		/* obs#86, vstack#20 (ABI 5): decoders opened from a whole frame this window; a bpp swap
		 * the receiver has seen in its last 2 levels opens none. Before fec_repaired, so the line
		 * still ends in `fec_repaired=N (issue 1387)` for its readers. */
		(unsigned)(now.decoder_opens - prev.decoder_opens), now.fec_repaired - prev.fec_repaired);
	const double fps = window_s > 0.0 ? (double)frames / window_s : 0.0;
	cb_jxs_state().publish_window(s, (uint32_t)(fps * 100.0 + 0.5), bpp_x100, now.lost_slices - prev.lost_slices,
				      undecodable, now.dropped_unread - prev.dropped_unread,
				      now.report_errors - prev.report_errors, -1);
}

/* Sleep up to `ns` in 50 ms steps, returning early when the source stops. */
static void jxs_sleep(jxs_source *s, uint64_t ns)
{
	const uint64_t end = os_gettime_ns() + ns;
	while (s->running.load() && os_gettime_ns() < end)
		os_sleep_ms(50);
}

static void jxs_thread(jxs_source *s)
{
	os_set_thread_name("jxs-source");
	{
		/* in the table from the start: a source no sender reaches reads DOWN, not absent */
		uint64_t gen0 = 0;
		jxs_state_entry(s, jxs_read_config(s, &gen0));
	}
	cbjxs_receiver *rx = nullptr;
	uint64_t open_gen = 0;
	cb_jxs_config open_cfg = {};
	char open_sender[CB_JXS_SENDER_MAX] = "";    /* obs#134: the setting last handed to the receiver */
	char applied_sender[CB_JXS_SENDER_MAX] = ""; /* obs#134: the last sender the library accepted */
	/* obs#164: jxs_nice 0 = the nice this thread started with; asked_nice = the last one asked for */
	const int start_nice = getpriority(PRIO_PROCESS, 0);
	int asked_nice = start_nice;
	cbjxs_stats prev = {};
	cbjxs_hold_stats hold_prev = {};
	uint64_t last_status_ns = 0;
	uint64_t last_frame_ns = 0;
	/* libobs starts every source as connected (obs_source_init), so start from true: the first
	 * evaluation then pushes "not connected" for a source no sender has reached yet. */
	bool connected = true;
	bool open_failure_logged = false;
	uint64_t reopens_window = 0;
	uint64_t opens = 0;
	uint32_t width = 0, height = 0;
	char err[256];
	/* The LOCK indicator's connected flag follows the frames, on every path (a port that stays
	 * taken, a failing socket) -- never only on the frame path. */
	auto note_connected = [&](uint64_t now) {
		const bool c = cb_jxs_connected(now, last_frame_ns);
		if (c == connected)
			return;
		connected = c;
		jxs_set_connected(s, c);
		obs_log(LOG_INFO, "jxs-source '%s': %s (issue 1387)", obs_source_get_name(s->source),
			c ? "frames arriving" : "not connected -- no frame for 3 s (or none yet)");
	};

	while (s->running.load()) {
		uint64_t gen = 0;
		char sender[CB_JXS_SENDER_MAX];
		int nice = 0;
		const cb_jxs_config cfg = jxs_read_config(s, &gen, sender, &nice);
		if (nice == 0)
			nice = start_nice;
		if (nice != asked_nice) {
			asked_nice = nice;
			/* obs#164: the library's running threads keep their nice, so a real change reopens (not a
			 * refused one, nor one back to the nice this thread still has) */
			const int had_nice = getpriority(PRIO_PROCESS, 0);
			if (jxs_apply_nice(s, nice) && rx && nice != had_nice) {
				cbjxs_close(rx);
				rx = nullptr;
			}
		}
		if (rx && gen != open_gen && cb_jxs_reopen_needed(open_cfg, cfg)) {
			obs_log(LOG_INFO, "jxs-source '%s': settings changed -- reopening the receiver (issue 1387)",
				obs_source_get_name(s->source));
			cbjxs_close(rx);
			rx = nullptr;
		}
		open_gen = gen;
		if (rx && cfg.max_bpp != open_cfg.max_bpp) {
			/* only the report's cap changes: the socket, the decoder and the report sequence stay */
			cbjxs_set_max_bpp(rx, cfg.max_bpp);
			obs_log(LOG_INFO, "jxs-source '%s': max bpp %u -> %u (0 = no limit), sent in the next report (issue 1387)",
				obs_source_get_name(s->source), (unsigned)open_cfg.max_bpp, (unsigned)cfg.max_bpp);
			open_cfg.max_bpp = cfg.max_bpp;
		}
		if (rx && strcmp(sender, open_sender) != 0) {
			/* obs#134: the sender filter follows the setting on the open receiver, no reopen */
			jxs_apply_sender(s, rx, sender, applied_sender, false);
			memcpy(open_sender, sender, sizeof open_sender);
		}
		if (rx && cfg.latency_ms != open_cfg.latency_ms) {
			/* the late bound follows the genlock latency through the report, no reopen */
			cbjxs_set_late_ms(rx, cb_jxs_late_ms(cfg.latency_ms));
			obs_log(LOG_INFO, "jxs-source '%s': late after %u ms (genlock latency %u ms) (issue 1387)",
				obs_source_get_name(s->source), (unsigned)cb_jxs_late_ms(cfg.latency_ms),
				(unsigned)cfg.latency_ms);
			open_cfg.latency_ms = cfg.latency_ms;
		}
		if (!rx) {
			err[0] = '\0';
			rx = cbjxs_open(cfg.port, cfg.camera, cfg.max_bpp, err, sizeof err);
			if (!rx) {
				jxs_state_entry(s, cfg, err[0] ? err : "no reason given");
				if (!open_failure_logged)
					obs_log(LOG_WARNING,
						"jxs-source '%s': cannot listen on UDP %u: %s -- retrying every second (issue 1387)",
						obs_source_get_name(s->source), (unsigned)cfg.port, err);
				open_failure_logged = true;
				note_connected(os_gettime_ns());
				jxs_sleep(s, JXS_REOPEN_DELAY_NS);
				continue;
			}
			open_failure_logged = false;
			open_cfg = cfg;
			jxs_apply_decoder_cores(s, rx, cfg);
			cbjxs_set_late_ms(rx, cb_jxs_late_ms(cfg.latency_ms));
			jxs_apply_hold(s, rx, cfg);
			jxs_apply_sender(s, rx, sender, applied_sender, true);
			memcpy(open_sender, sender, sizeof open_sender);
			jxs_state_entry(s, cfg);
			if (opens++ > 0)
				reopens_window++;
			cbjxs_get_stats(rx, &prev);
			/* the hold's counters start at the open; this take also restarts max_missing_dgrams */
			hold_prev = {};
			cbjxs_take_hold_stats(rx, &hold_prev);
			last_status_ns = os_gettime_ns();
			obs_log(LOG_INFO,
				"jxs-source '%s': listening on UDP %u (camera %u, 0 = the first heard; max bpp %u, 0 = no limit; receive buffer %" PRId64 " bytes) -- JPEG XS on the genlock FIFO, the receiver report back to the sender (ABI %u) (issue 1387)",
				obs_source_get_name(s->source), (unsigned)cbjxs_local_port(rx), (unsigned)cfg.camera,
				(unsigned)cfg.max_bpp, cbjxs_recv_buffer_bytes(rx), cbjxs_abi_version());
			/* obs#86: a library from another vstack tag than the header reads its stats in
			 * another layout (an older one leaves decoder_opens 0) */
			if (cbjxs_abi_version() != CBJXS_ABI_VERSION)
				obs_log(LOG_WARNING,
					"jxs-source '%s': the JPEG XS library is ABI %u, this build expects ABI %u: its counters may read wrong (obs#86)",
					obs_source_get_name(s->source), cbjxs_abi_version(), (unsigned)CBJXS_ABI_VERSION);
		}

		cbjxs_frame f = {};
		const int r = cbjxs_next_frame(rx, JXS_POLL_MS, &f);
		const uint64_t now = os_gettime_ns();
		if (r == 1) {
			jxs_output_frame(s, f);
			width = f.width;
			height = f.height;
			last_frame_ns = now;
			cb_jxs_state().note_frame(s, now);
		} else if (r < 0) {
			char e[256] = "";
			cbjxs_take_error(rx, e, sizeof e);
			obs_log(LOG_WARNING, "jxs-source '%s': receiver failed (%d): %s -- reopening (issue 1387)",
				obs_source_get_name(s->source), r, e);
			cbjxs_close(rx);
			rx = nullptr;
			note_connected(now);
			jxs_sleep(s, JXS_REOPEN_DELAY_NS);
			continue;
		}
		note_connected(now);
		if (now - last_status_ns >= CB_JXS_STATUS_PERIOD_NS) {
			cbjxs_stats st = {};
			cbjxs_get_stats(rx, &st);
			cbjxs_hold_stats hold = {};
			cbjxs_take_hold_stats(rx, &hold);
			jxs_state_entry(s, open_cfg);
			jxs_log_status(s, st, prev, (double)(now - last_status_ns) / 1e9, width, height, reopens_window, hold,
				       hold_prev);
			char e[256] = "";
			if (cbjxs_take_error(rx, e, sizeof e) > 0)
				obs_log(LOG_WARNING, "jxs-source '%s': last error: %s (issue 1387)",
					obs_source_get_name(s->source), e);
			prev = st;
			hold_prev = hold;
			reopens_window = 0;
			last_status_ns = now;
		}
	}
	if (rx)
		cbjxs_close(rx);
	jxs_set_connected(s, false);
	cb_jxs_state().remove(s);
}

static const char *jxs_source_getname(void *)
{
	return "Camera-box JPEG XS (issue 1387)";
}

/* issue 1387 (owner 1.11.2026): the "Kamera" list. camera-box's tests/distroav_jxs_pick_1387.rs lifts this block,
 * from the item struct to the end of the modified callback, and runs it against a fake obs_data. */
struct jxs_pick_item {
	std::string value;
	std::string label;
	std::string sender; /* obs#147: the camera's jxs_sender; "" = anyone */
};

/* obs#147 (camera-box#1561): the sender a manifest entry declares: `inputs[i].sender` (next to
 * `label`), or without one the entry's own settings.jxs_sender (the program entry). "" = anyone. A
 * value the receiver would refuse reads as "" too, with a warning: a refused sender keeps the
 * previous camera's filter on (jxs_apply_sender), and the picked camera would stay black. */
static std::string jxs_declared_sender(obs_data_t *input, obs_data_t *st)
{
	char sender[CB_JXS_SENDER_MAX];
	const char *declared = obs_data_get_string(input, "sender");
	bool ok = cb_jxs_sender_setting(sender, sizeof sender, declared);
	if (ok && !sender[0]) {
		declared = obs_data_get_string(st, PROP_JXS_SENDER);
		ok = cb_jxs_sender_setting(sender, sizeof sender, declared);
	}
	if (ok && (!sender[0] || cb_jxs_ipv4_ok(sender)))
		return sender;
	obs_log(LOG_WARNING,
		"jxs-source: the manifest's sender \"%s\" is not an IPv4 address -- a pick of that camera takes any sender (obs#147)",
		declared);
	return "";
}

/* The cameras the box declares, in manifest order, one item per valid (port, camera) pair of the
 * manifest's `inputs`, each pair once. A missing file is no item; an unparseable one reads as an
 * empty object (libobs), also no item. */
static std::vector<jxs_pick_item> jxs_declared_cameras(const char *path)
{
	std::vector<jxs_pick_item> items;
	obs_data_t *manifest = obs_data_create_from_json_file(path);
	obs_data_array_t *inputs = obs_data_get_array(manifest, "inputs");
	const size_t n = obs_data_array_count(inputs);
	for (size_t i = 0; i < n; i++) {
		obs_data_t *input = obs_data_array_item(inputs, i);
		obs_data_t *st = obs_data_get_obj(input, "settings");
		const long long port = obs_data_get_int(st, "jxs_port");
		const long long camera = obs_data_get_int(st, "jxs_camera");
		char value[CB_JXS_PICK_VALUE_MAX];
		char label[CB_JXS_PICK_LABEL_MAX];
		if (st && cb_jxs_pick_value(value, sizeof value, port, camera) &&
		    cb_jxs_pick_label_named(label, sizeof label, port, camera,
					    obs_data_get_string(input, "label"))) { /* obs#134: inputs[i].label */
			bool seen = false;
			for (const jxs_pick_item &it : items)
				seen = seen || it.value == value;
			if (!seen)
				items.push_back({value, label, jxs_declared_sender(input, st)});
		}
		obs_data_release(st);
		obs_data_release(input);
	}
	obs_data_array_release(inputs);
	obs_data_release(manifest);
	return items;
}

/* Fill the list: the declared cameras, then the custom entry. For an input (s set), the shown pick
 * follows its pair (the seeder, rig-mode and an obs-websocket write set only the pair), so opening
 * the properties never applies a stale pick: libobs runs every modified callback once with the
 * settings right after this (obs_source_properties). */
static void jxs_pick_list(obs_property_t *list, jxs_source *s)
{
	const std::vector<jxs_pick_item> items = jxs_declared_cameras(JXS_SEED_MANIFEST);
	std::vector<const char *> values;
	for (const jxs_pick_item &it : items) {
		obs_property_list_add_string(list, it.label.c_str(), it.value.c_str());
		values.push_back(it.value.c_str());
	}
	obs_property_list_add_string(list, "Vlastné (UDP port a Camera id nižšie)", CB_JXS_PICK_CUSTOM);
	if (!s)
		return;
	obs_data_t *settings = obs_source_get_settings(s->source);
	char shown[CB_JXS_PICK_VALUE_MAX];
	cb_jxs_pick_shown(shown, sizeof shown, obs_data_get_int(settings, PROP_JXS_PORT),
			  obs_data_get_int(settings, PROP_JXS_CAMERA), values.data(), values.size());
	if (strcmp(obs_data_get_string(settings, PROP_JXS_PICK), shown) != 0)
		obs_data_set_string(settings, PROP_JXS_PICK, shown);
	obs_data_release(settings);
}

/* A picked camera writes the pair and its sender (and refreshes, so the fields show them); the custom
 * entry leaves them to the operator. obs#147: the old camera's jxs_sender would refuse the picked
 * camera's datagrams as foreign (vstack#47) and the input would stay black, so a camera with no
 * declared sender writes "" (anyone). An unchanged pair (opening the properties) writes nothing. */
static bool jxs_pick_modified(obs_properties_t *, obs_property_t *, obs_data_t *settings)
{
	uint16_t port = 0;
	uint8_t camera = 0;
	if (!cb_jxs_pick_parse(obs_data_get_string(settings, PROP_JXS_PICK), &port, &camera))
		return false;
	if (obs_data_get_int(settings, PROP_JXS_PORT) == port && obs_data_get_int(settings, PROP_JXS_CAMERA) == camera)
		return false;
	obs_data_set_int(settings, PROP_JXS_PORT, port);
	obs_data_set_int(settings, PROP_JXS_CAMERA, camera);
	const std::string picked = obs_data_get_string(settings, PROP_JXS_PICK);
	std::string sender;
	for (const jxs_pick_item &it : jxs_declared_cameras(JXS_SEED_MANIFEST)) {
		if (it.value == picked)
			sender = it.sender;
	}
	obs_data_set_string(settings, PROP_JXS_SENDER, sender.c_str());
	return true;
}

static void jxs_source_getdefaults(obs_data_t *settings)
{
	obs_data_set_default_string(settings, PROP_JXS_PICK, CB_JXS_PICK_CUSTOM);
	obs_data_set_default_int(settings, PROP_JXS_PORT, CB_JXS_PORT_DEFAULT);
	obs_data_set_default_int(settings, PROP_JXS_CAMERA, 0);
	obs_data_set_default_int(settings, PROP_JXS_MAX_BPP, 0);
	obs_data_set_default_string(settings, PROP_JXS_DECODER_CORES, "");
	obs_data_set_default_int(settings, PROP_JXS_HOLD_MS, 0);
	obs_data_set_default_int(settings, PROP_JXS_NICE, CB_JXS_NICE_DEFAULT);
	obs_data_set_default_string(settings, PROP_JXS_SENDER, "");
	obs_data_set_default_bool(settings, PROP_GENLOCK_FIFO, true);
	obs_data_set_default_int(settings, PROP_GENLOCK_LATENCY_MS_SRC, CB_JXS_LATENCY_MS_MIN);
	obs_data_set_default_bool(settings, PROP_BURN, false);
	obs_data_set_default_bool(settings, PROP_GENLOCK_GRID, true);
}

static obs_properties_t *jxs_source_getproperties(void *data)
{
	obs_properties_t *props = obs_properties_create();
	obs_property_t *pick =
		obs_properties_add_list(props, PROP_JXS_PICK, "Kamera", OBS_COMBO_TYPE_LIST, OBS_COMBO_FORMAT_STRING);
	jxs_pick_list(pick, static_cast<jxs_source *>(data));
	obs_property_set_modified_callback(pick, jxs_pick_modified);
	obs_properties_add_int(props, PROP_JXS_PORT, "UDP port", 1, 65535, 1);
	obs_properties_add_int(props, PROP_JXS_CAMERA, "Camera id (CAM<N>, 0 = the first heard)", 0, 255, 1);
	obs_properties_add_int(props, PROP_JXS_MAX_BPP, "Highest bpp taken (0 = no limit)", 0, CB_JXS_MAX_BPP_LIMIT,
			       1);
	obs_properties_add_bool(props, PROP_GENLOCK_FIFO, "Genlock");
	obs_properties_add_int(props, PROP_GENLOCK_LATENCY_MS_SRC, "Genlock latency (ms)", CB_JXS_LATENCY_MS_MIN,
			       CB_JXS_LATENCY_MS_MAX, 1);
	obs_properties_add_text(props, PROP_JXS_DECODER_CORES, "Decoder cores (cpulist, e.g. 8-11; empty = the source thread's)",
				OBS_TEXT_DEFAULT);
	obs_properties_add_int(props, PROP_JXS_HOLD_MS, "Resend hold, ms (the sender's resend_hold_ms; 0 = off)", 0,
			       CB_JXS_HOLD_MS_MAX, 1);
	obs_properties_add_int(props, PROP_JXS_NICE, "Receive and decoder threads' nice (0 = unchanged)", CB_JXS_NICE_MIN,
			       CB_JXS_NICE_MAX, 1);
	obs_properties_add_text(props, PROP_JXS_SENDER, "Sender (IPv4, e.g. 10.77.9.21; empty = any)",
				OBS_TEXT_DEFAULT);
	obs_properties_add_bool(props, PROP_BURN, "Measurement burn (test only)");
	obs_properties_add_bool(props, PROP_GENLOCK_GRID, "Genlock fixed grid (camera)");
	return props;
}

/* Runs on the graphics thread (async video source): store, never block. */
static void jxs_source_update(void *data, obs_data_t *settings)
{
	auto s = static_cast<jxs_source *>(data);
	cb_jxs_config cfg = {cb_jxs_port(obs_data_get_int(settings, PROP_JXS_PORT)),
			     cb_jxs_camera(obs_data_get_int(settings, PROP_JXS_CAMERA)),
			     cb_jxs_max_bpp(obs_data_get_int(settings, PROP_JXS_MAX_BPP)),
			     cb_jxs_clamp_latency_ms(obs_data_get_int(settings, PROP_GENLOCK_LATENCY_MS_SRC)),
			     {0},
			     cb_jxs_hold_ms(obs_data_get_int(settings, PROP_JXS_HOLD_MS))};
	const char *cores = obs_data_get_string(settings, PROP_JXS_DECODER_CORES);
	if (!cb_jxs_set_decoder_cores(&cfg, cores))
		obs_log(LOG_WARNING,
			"jxs-source '%s': decoder cores \"%s\" is longer than %zu characters -- not applied, the decoder runs on the source thread's cores (obs#100)",
			obs_source_get_name(s->source), cores, sizeof cfg.decoder_cores - 1);
	char sender[CB_JXS_SENDER_MAX];
	const bool sender_ok =
		cb_jxs_sender_setting(sender, sizeof sender, obs_data_get_string(settings, PROP_JXS_SENDER));
	if (!sender_ok)
		obs_log(LOG_WARNING,
			"jxs-source '%s': sender \"%s\" is longer than %zu characters -- refused, the previous sender stays (obs#134)",
			obs_source_get_name(s->source), obs_data_get_string(settings, PROP_JXS_SENDER),
			sizeof sender - 1);
	{
		std::lock_guard<std::mutex> lock(s->config_mutex);
		s->config = cfg;
		s->nice = cb_jxs_nice(obs_data_get_int(settings, PROP_JXS_NICE));
		if (sender_ok)
			memcpy(s->sender, sender, sizeof sender);
		s->config_gen++;
	}
	const jxs_genlock_api &g = jxs_genlock();
	if (g.set_fifo)
		g.set_fifo(s->source, obs_data_get_bool(settings, PROP_GENLOCK_FIFO));
	if (g.set_latency_ms)
		g.set_latency_ms(s->source,
				 cb_jxs_clamp_latency_ms(obs_data_get_int(settings, PROP_GENLOCK_LATENCY_MS_SRC)));
	if (g.set_burn)
		g.set_burn(s->source, obs_data_get_bool(settings, PROP_BURN));
	if (g.set_grid)
		g.set_grid(s->source, obs_data_get_bool(settings, PROP_GENLOCK_GRID));
}

static void *jxs_source_create(obs_data_t *settings, obs_source_t *source)
{
	auto s = new jxs_source();
	s->source = source;
	jxs_source_update(s, settings);
	s->running = true;
	s->thread = std::thread(jxs_thread, s);
	return s;
}

static void jxs_source_destroy(void *data)
{
	auto s = static_cast<jxs_source *>(data);
	s->running = false;
	if (s->thread.joinable())
		s->thread.join();
	delete s;
}

struct obs_source_info create_jxs_source_info()
{
	struct obs_source_info info = {};
	info.id = JXS_SOURCE_ID;
	info.type = OBS_SOURCE_TYPE_INPUT;
	info.output_flags = OBS_SOURCE_ASYNC_VIDEO | OBS_SOURCE_DO_NOT_DUPLICATE;
	info.get_name = jxs_source_getname;
	info.get_defaults = jxs_source_getdefaults;
	info.get_properties = jxs_source_getproperties;
	info.update = jxs_source_update;
	info.create = jxs_source_create;
	info.destroy = jxs_source_destroy;
	info.icon_type = OBS_ICON_TYPE_CAMERA;
	return info;
}

/* camera-box issue 1387: the JPEG XS state table, read by the frontend's JPEG XS indicator once a
 * second. A libobs proc handler on the global handler (no new link between the plugin and the
 * frontend); a build without this plugin part (the Windows bundle) has no such procedure, and the
 * frontend reads that as OFF. The returned JSON is a copy: nothing outside the table's mutex is
 * shared. */
static void jxs_state_proc(void *, calldata_t *cd)
{
	const std::string json = cb_jxs_state().json(os_gettime_ns());
	calldata_set_string(cd, "json", json.c_str());
}

void camera_box_jxs_state_register()
{
	proc_handler_add(obs_get_proc_handler(), "void camera_box_jxs_state(out string json)", jxs_state_proc,
			 nullptr);
	obs_log(LOG_INFO, "jxs-state-proc: camera_box_jxs_state registered on the global proc handler (issue 1387)");
}
