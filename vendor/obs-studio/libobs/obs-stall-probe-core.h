/*
 * obs#110 (camera-box#1553, strih-pp 28.11.2026): the stall probe's pure parts.
 *
 * 'CG-obs' stalled ~100 ms twice in one PP service. The receive thread's cache_video, the render
 * thread's CG-obs tick and the JPEG XS encode all took ~100 ms at 11:41, and at 12:44 the program
 * lagged with no slow tick at all. The log could not say whether a lock wait, an alloc, the copy,
 * page faults / swap-in or a descheduled thread took the time. The probe answers that.
 *
 * Split (camera-box's condition (a): nothing may add delay to the render, receive or encode path):
 * - The HOT threads (NDI receive -> obs_source_output_video, the graphics loop, the video output
 *   thread) only read clocks and getrusage(RUSAGE_THREAD). A call over the slow bar fills one
 *   sp_record and pushes it into a bounded lock-free ring (sp_ring_push): no lock, no wait, no
 *   allocation, no formatting, never while holding async_mutex. A full ring drops the record and
 *   counts it.
 * - ONE helper thread (obs-stall-probe.c) samples /proc/pressure/{memory,cpu,io} and /proc/vmstat
 *   every 100 ms, drains the ring, and logs each record with the box's deltas over its window
 *   (sp_format). It alone formats and writes.
 *
 * This header has no libobs dependency: tests/vendored/tests/stall_probe_core_110.rs compiles it
 * as is into a C harness (multi-producer ring stress, parsers, window pick, line format).
 */
#pragma once

#include <stdarg.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* ---------------------------------------------------------------------------------------------- */
/* records */

enum sp_kind {
	SP_KIND_OUTPUT_VIDEO = 1, /* obs_source_output_video on a source's receive thread */
	SP_KIND_ASYNC_TICK = 2,   /* async_tick on the graphics thread (async_mutex wait / held) */
	SP_KIND_GRAPHICS = 3,     /* one graphics loop iteration */
	SP_KIND_VIDEO_OUT = 4,    /* one frame of the video output thread's raw callbacks */
};

/* phase_ns slots per kind */
enum {
	SP_OV_LOCK_WAIT = 0, /* cache_video: waiting for async_mutex */
	SP_OV_LOCKED = 1,    /* cache_video: work under async_mutex (drop-cap, cache free/alloc) */
	SP_OV_COPY = 2,      /* cache_video: copy_frame_data, outside the lock */
	SP_OV_QUEUE = 3,     /* the second async_mutex section (wait + FIFO push) */

	SP_AT_LOCK_WAIT = 0, /* async_tick: waiting for async_mutex */
	SP_AT_LOCKED = 1,    /* async_tick: held async_mutex */

	SP_GR_BEGIN = 0,    /* update_active_states + gs_begin_frame */
	SP_GR_TICK = 1,     /* tick_sources */
	SP_GR_OUTPUT = 2,   /* output_frames: program render, stage/download, output copy */
	SP_GR_DRM = 3,      /* obs_drm_output_on_frame hand-off */
	SP_GR_DISPLAYS = 4, /* render_displays */
	SP_GR_TASKS = 5,    /* execute_graphics_tasks + the frame's bookkeeping */
	SP_GR_SLEEP = 6,    /* video_sleep, whole call (sleep + encoder-group / raw hand-off) */
	SP_GR_WAKE_LATE = 7, /* how far past the frame deadline the sleep returned (woke late, or the work overran) */
	/* obs#132: the slowest display of the iteration (value[1] = its id), and the shared context */
	SP_GR_DISP_MAKE_CURRENT = 8, /* gs_load_swapchain: eglMakeCurrent on the window surface */
	SP_GR_DISP_RESIZE = 9,       /* gs_resize */
	SP_GR_DISP_DRAW = 10,        /* begin_scene + draw callbacks + end_scene */
	SP_GR_DISP_SWAP = 11,        /* gs_present: eglSwapInterval + eglSwapBuffers */
	SP_GR_DISP_CTX = 12,         /* render_displays' gs_enter_context + gs_leave_context */

	SP_VO_CALLBACKS = 0, /* all raw callbacks of the frame */
	SP_VO_SLOWEST = 1,   /* the slowest one */
};

#define SP_MAX_PHASES 13
#define SP_NAME_LEN 48

/* GRAPHICS value[1]: the slowest display's id; this bit marks the Multiview (= OBS_DISPLAY_PROBE_MV) */
#define SP_GR_DISPLAY_MV (1ULL << 32)

#define SP_RECORD_HAS_RUSAGE 1u

/* OUTPUT_VIDEO value[1] bits */
#define SP_OV_FORMAT_FREED 1u /* a format/size change freed the cache */
#define SP_OV_DROPPED_CAP 2u  /* the FIFO was at its drop-cap: force-drained, the frame dropped */

/* per-thread getrusage(RUSAGE_THREAD) deltas over the record's span */
struct sp_rusage {
	uint64_t utime_us;
	uint64_t stime_us;
	uint64_t minflt;
	uint64_t majflt;
	uint64_t nvcsw;  /* voluntary switches: blocked (a lock, I/O, a page-in, a sleep) */
	uint64_t nivcsw; /* involuntary switches: preempted (CPU contention) */
};

struct sp_record {
	uint32_t kind;
	uint32_t flags;
	uint64_t start_ns; /* os_gettime_ns (CLOCK_MONOTONIC) */
	uint64_t end_ns;
	uint64_t phase_ns[SP_MAX_PHASES];
	/* kind-specific: OUTPUT_VIDEO value[0] = width << 32 | height of a frame cache_video allocated
	 * (0 = a cached frame was reused), value[1] = SP_OV_* bits; GRAPHICS value[0] = frames
	 * counted lagged by that iteration's sleep, value[1] = the slowest display's id (obs#132); VIDEO_OUT value[0] = callbacks run, value[1] = the
	 * slowest callback's function address (named by dladdr on the helper thread). */
	uint64_t value[2];
	struct sp_rusage ru;
	char name[SP_NAME_LEN];
};

/* A bounded copy of a source name into the record: a byte loop, no formatting. */
static inline void sp_record_set_name(struct sp_record *rec, const char *name)
{
	size_t i = 0;
	if (name) {
		for (; i < SP_NAME_LEN - 1 && name[i]; i++)
			rec->name[i] = name[i];
	}
	rec->name[i] = 0;
}

/* ---------------------------------------------------------------------------------------------- */
/* the ring: Dmitry Vyukov's bounded MPMC queue. Producers never wait: a full ring returns false
 * at once and counts the drop. A CAS retry only happens when another producer claimed the same
 * slot in the same instant (lock-free, no lock and no sleep). */

#define SP_RING_CAP 256 /* power of two */

struct sp_cell {
	_Atomic size_t seq;
	struct sp_record rec;
};

struct sp_ring {
	struct sp_cell cells[SP_RING_CAP];
	_Atomic size_t head; /* next slot a producer claims */
	_Atomic size_t tail; /* next slot the consumer reads */
	_Atomic uint64_t pushed;
	_Atomic uint64_t dropped;
};

static inline void sp_ring_init(struct sp_ring *r)
{
	for (size_t i = 0; i < SP_RING_CAP; i++)
		atomic_store_explicit(&r->cells[i].seq, i, memory_order_relaxed);
	atomic_store_explicit(&r->head, 0, memory_order_relaxed);
	atomic_store_explicit(&r->tail, 0, memory_order_relaxed);
	atomic_store_explicit(&r->pushed, 0, memory_order_relaxed);
	atomic_store_explicit(&r->dropped, 0, memory_order_relaxed);
}

static inline bool sp_ring_push(struct sp_ring *r, const struct sp_record *rec)
{
	size_t pos = atomic_load_explicit(&r->head, memory_order_relaxed);
	struct sp_cell *cell;
	for (;;) {
		cell = &r->cells[pos & (SP_RING_CAP - 1)];
		const size_t seq = atomic_load_explicit(&cell->seq, memory_order_acquire);
		const intptr_t dif = (intptr_t)seq - (intptr_t)pos;
		if (dif == 0) {
			if (atomic_compare_exchange_weak_explicit(&r->head, &pos, pos + 1, memory_order_relaxed,
								  memory_order_relaxed))
				break;
		} else if (dif < 0) {
			atomic_fetch_add_explicit(&r->dropped, 1, memory_order_relaxed);
			return false;
		} else {
			pos = atomic_load_explicit(&r->head, memory_order_relaxed);
		}
	}
	cell->rec = *rec;
	atomic_store_explicit(&cell->seq, pos + 1, memory_order_release);
	atomic_fetch_add_explicit(&r->pushed, 1, memory_order_relaxed);
	return true;
}

static inline bool sp_ring_pop(struct sp_ring *r, struct sp_record *out)
{
	size_t pos = atomic_load_explicit(&r->tail, memory_order_relaxed);
	struct sp_cell *cell;
	for (;;) {
		cell = &r->cells[pos & (SP_RING_CAP - 1)];
		const size_t seq = atomic_load_explicit(&cell->seq, memory_order_acquire);
		const intptr_t dif = (intptr_t)seq - (intptr_t)(pos + 1);
		if (dif == 0) {
			if (atomic_compare_exchange_weak_explicit(&r->tail, &pos, pos + 1, memory_order_relaxed,
								  memory_order_relaxed))
				break;
		} else if (dif < 0) {
			return false;
		} else {
			pos = atomic_load_explicit(&r->tail, memory_order_relaxed);
		}
	}
	*out = cell->rec;
	atomic_store_explicit(&cell->seq, pos + SP_RING_CAP, memory_order_release);
	return true;
}

/* ---------------------------------------------------------------------------------------------- */
/* box samples (helper thread only) */

#define SP_HAVE_PSI_MEM 1u
#define SP_HAVE_PSI_CPU 2u
#define SP_HAVE_PSI_IO 4u
#define SP_HAVE_VMSTAT 8u

struct sp_sample {
	uint64_t t_ns;
	uint32_t have;
	/* PSI cumulative stall time, microseconds (the `total=` field) */
	uint64_t mem_some_us, mem_full_us;
	uint64_t cpu_some_us;
	uint64_t io_some_us, io_full_us;
	/* /proc/vmstat counters */
	uint64_t pgmajfault, pswpin, pswpout;
};

static inline bool sp_parse_u64(const char *p, uint64_t *out)
{
	if (*p < '0' || *p > '9')
		return false;
	uint64_t v = 0;
	while (*p >= '0' && *p <= '9')
		v = v * 10 + (uint64_t)(*p++ - '0');
	*out = v;
	return true;
}

/* A /proc/pressure/<x> file: "some avg10=.. avg60=.. avg300=.. total=N\nfull ... total=N\n".
 * Returns a mask: 1 = some found, 2 = full found. */
static inline unsigned sp_parse_psi(const char *buf, uint64_t *some_us, uint64_t *full_us)
{
	unsigned found = 0;
	const char *line = buf;
	while (line && *line) {
		const bool some = strncmp(line, "some ", 5) == 0;
		const bool full = strncmp(line, "full ", 5) == 0;
		const char *eol = strchr(line, '\n');
		if (some || full) {
			const char *t = strstr(line, "total=");
			if (t && (!eol || t < eol)) {
				uint64_t v;
				if (sp_parse_u64(t + 6, &v)) {
					if (some) {
						*some_us = v;
						found |= 1u;
					} else {
						*full_us = v;
						found |= 2u;
					}
				}
			}
		}
		line = eol ? eol + 1 : NULL;
	}
	return found;
}

/* /proc/vmstat: "name value" lines. Returns a mask: 1 pgmajfault, 2 pswpin, 4 pswpout. */
static inline unsigned sp_parse_vmstat(const char *buf, uint64_t *pgmajfault, uint64_t *pswpin, uint64_t *pswpout)
{
	unsigned found = 0;
	const char *line = buf;
	while (line && *line) {
		const char *eol = strchr(line, '\n');
		uint64_t v;
		if (strncmp(line, "pgmajfault ", 11) == 0 && sp_parse_u64(line + 11, &v)) {
			*pgmajfault = v;
			found |= 1u;
		} else if (strncmp(line, "pswpin ", 7) == 0 && sp_parse_u64(line + 7, &v)) {
			*pswpin = v;
			found |= 2u;
		} else if (strncmp(line, "pswpout ", 8) == 0 && sp_parse_u64(line + 8, &v)) {
			*pswpout = v;
			found |= 4u;
		}
		line = eol ? eol + 1 : NULL;
	}
	return found;
}

/* The sample history: a ring of the last SP_HIST samples, oldest first by time. */
#define SP_HIST 64

struct sp_history {
	struct sp_sample s[SP_HIST];
	size_t next;  /* slot of the next sample */
	size_t count; /* samples held, <= SP_HIST */
};

static inline void sp_history_add(struct sp_history *h, const struct sp_sample *s)
{
	h->s[h->next] = *s;
	h->next = (h->next + 1) % SP_HIST;
	if (h->count < SP_HIST)
		h->count++;
}

static inline const struct sp_sample *sp_history_at(const struct sp_history *h, size_t i)
{
	/* i = 0 is the oldest held sample */
	return &h->s[(h->next + SP_HIST - h->count + i) % SP_HIST];
}

/* The box window around [start, end]: *a = the newest sample at or before start (else the oldest
 * held), *b = the oldest sample at or after end (else the newest held). false when nothing held. */
static inline bool sp_history_window(const struct sp_history *h, uint64_t start_ns, uint64_t end_ns,
				     const struct sp_sample **a, const struct sp_sample **b)
{
	if (!h->count)
		return false;
	*a = sp_history_at(h, 0);
	*b = sp_history_at(h, h->count - 1);
	for (size_t i = 0; i < h->count; i++) {
		const struct sp_sample *s = sp_history_at(h, i);
		if (s->t_ns <= start_ns)
			*a = s;
	}
	for (size_t i = h->count; i > 0; i--) {
		const struct sp_sample *s = sp_history_at(h, i - 1);
		if (s->t_ns >= end_ns)
			*b = s;
	}
	return true;
}

/* ---------------------------------------------------------------------------------------------- */
/* the log line (helper thread only) */

static inline double sp_ms(uint64_t ns)
{
	return (double)ns / 1000000.0;
}

static inline uint64_t sp_delta(uint64_t a, uint64_t b)
{
	return b >= a ? b - a : 0;
}

/* Appends to buf at *len, never past n (a truncated line stays NUL-terminated). */
static inline void sp_cat(char *buf, size_t n, size_t *len, const char *fmt, ...)
	__attribute__((format(printf, 4, 5)));

static inline void sp_cat(char *buf, size_t n, size_t *len, const char *fmt, ...)
{
	if (*len >= n)
		return;
	va_list ap;
	va_start(ap, fmt);
	const int w = vsnprintf(buf + *len, n - *len, fmt, ap);
	va_end(ap);
	if (w < 0)
		return;
	*len += (size_t)w;
	if (*len >= n)
		*len = n - 1;
}

/* One `stall-probe:` line for a record. `clock` is the record's start as local wall time
 * ("HH:MM:SS.mmm", the helper converts), `slowest_fn` the dladdr name of a VIDEO_OUT record's
 * slowest callback (NULL elsewhere). a/b = the box window (NULL = no samples). */
static inline size_t sp_format(char *buf, size_t n, const struct sp_record *r, const char *clock,
			       const char *slowest_fn, const struct sp_sample *a, const struct sp_sample *b)
{
	size_t len = 0;
	buf[0] = 0;
	const uint64_t wall = sp_delta(r->start_ns, r->end_ns);
	const uint64_t *p = r->phase_ns;

	switch (r->kind) {
	case SP_KIND_OUTPUT_VIDEO:
		sp_cat(buf, n, &len, "stall-probe: output_video '%s' at %s wall=%.2fms lock_wait=%.2fms locked=%.2fms ",
		       r->name, clock, sp_ms(wall), sp_ms(p[SP_OV_LOCK_WAIT]), sp_ms(p[SP_OV_LOCKED]));
		if (r->value[1] & SP_OV_DROPPED_CAP)
			sp_cat(buf, n, &len, "dropped=cap");
		else if (r->value[0])
			sp_cat(buf, n, &len, "alloc=%ux%u", (unsigned)(r->value[0] >> 32),
			       (unsigned)(r->value[0] & 0xffffffffu));
		else
			sp_cat(buf, n, &len, "alloc=reused");
		sp_cat(buf, n, &len, "%s copy=%.2fms queue=%.2fms",
		       (r->value[1] & SP_OV_FORMAT_FREED) ? " cache_freed=format" : "", sp_ms(p[SP_OV_COPY]),
		       sp_ms(p[SP_OV_QUEUE]));
		break;
	case SP_KIND_ASYNC_TICK:
		sp_cat(buf, n, &len, "stall-probe: async_tick '%s' at %s wall=%.2fms lock_wait=%.2fms locked=%.2fms",
		       r->name, clock, sp_ms(wall), sp_ms(p[SP_AT_LOCK_WAIT]), sp_ms(p[SP_AT_LOCKED]));
		break;
	case SP_KIND_GRAPHICS:
		sp_cat(buf, n, &len,
		       "stall-probe: graphics loop at %s wall=%.2fms lagged=%llu begin=%.2fms tick=%.2fms "
		       "output=%.2fms drm=%.2fms displays=%.2fms tasks=%.2fms sleep=%.2fms past_deadline=%.2fms",
		       clock, sp_ms(wall), (unsigned long long)r->value[0], sp_ms(p[SP_GR_BEGIN]),
		       sp_ms(p[SP_GR_TICK]), sp_ms(p[SP_GR_OUTPUT]), sp_ms(p[SP_GR_DRM]), sp_ms(p[SP_GR_DISPLAYS]),
		       sp_ms(p[SP_GR_TASKS]), sp_ms(p[SP_GR_SLEEP]), sp_ms(p[SP_GR_WAKE_LATE]));
		/* obs#132: which display, and which call inside it */
		if (r->value[1] == 0)
			sp_cat(buf, n, &len, " display=none");
		else
			sp_cat(buf, n, &len, " display=%s%u", (r->value[1] & SP_GR_DISPLAY_MV) ? "mv" : "",
			       (unsigned)(r->value[1] & 0xffffffffu));
		sp_cat(buf, n, &len, " make_current=%.2fms resize=%.2fms draw=%.2fms swap=%.2fms ctx=%.2fms",
		       sp_ms(p[SP_GR_DISP_MAKE_CURRENT]), sp_ms(p[SP_GR_DISP_RESIZE]), sp_ms(p[SP_GR_DISP_DRAW]),
		       sp_ms(p[SP_GR_DISP_SWAP]), sp_ms(p[SP_GR_DISP_CTX]));
		break;
	case SP_KIND_VIDEO_OUT:
		sp_cat(buf, n, &len,
		       "stall-probe: video output thread at %s wall=%.2fms callbacks=%llu (%.2fms) slowest=%s %.2fms",
		       clock, sp_ms(wall), (unsigned long long)r->value[0], sp_ms(p[SP_VO_CALLBACKS]),
		       slowest_fn && *slowest_fn ? slowest_fn : "?", sp_ms(p[SP_VO_SLOWEST]));
		break;
	default:
		sp_cat(buf, n, &len, "stall-probe: kind %u at %s wall=%.2fms", r->kind, clock, sp_ms(wall));
		break;
	}

	if (r->flags & SP_RECORD_HAS_RUSAGE) {
		const uint64_t cpu_us = r->ru.utime_us + r->ru.stime_us;
		/* off_cpu = time the thread was not running. A graphics iteration's planned sleep is not
		 * a stall: it is left out (the span's rusage still covers it). */
		const uint64_t awake_ns = r->kind == SP_KIND_GRAPHICS ? sp_delta(p[SP_GR_SLEEP], wall) : wall;
		sp_cat(buf, n, &len,
		       " | thread cpu=%.2fms (user %.2f sys %.2f) off_cpu=%.2fms minflt=%llu majflt=%llu nvcsw=%llu "
		       "nivcsw=%llu",
		       (double)cpu_us / 1000.0, (double)r->ru.utime_us / 1000.0, (double)r->ru.stime_us / 1000.0,
		       awake_ns / 1000 > cpu_us ? (double)(awake_ns / 1000 - cpu_us) / 1000.0 : 0.0,
		       (unsigned long long)r->ru.minflt, (unsigned long long)r->ru.majflt,
		       (unsigned long long)r->ru.nvcsw, (unsigned long long)r->ru.nivcsw);
	}

	if (a && b) {
		const double from_s = ((double)a->t_ns - (double)r->start_ns) / 1e9;
		const double to_s = ((double)b->t_ns - (double)r->end_ns) / 1e9;
		sp_cat(buf, n, &len, " | box %+.2fs..%+.2fs:", from_s, to_s);
		const uint32_t have = a->have & b->have;
		if (have & SP_HAVE_PSI_MEM)
			sp_cat(buf, n, &len, " psi_mem some=%.1fms full=%.1fms",
			       (double)sp_delta(a->mem_some_us, b->mem_some_us) / 1000.0,
			       (double)sp_delta(a->mem_full_us, b->mem_full_us) / 1000.0);
		if (have & SP_HAVE_PSI_CPU)
			sp_cat(buf, n, &len, " psi_cpu some=%.1fms",
			       (double)sp_delta(a->cpu_some_us, b->cpu_some_us) / 1000.0);
		if (have & SP_HAVE_PSI_IO)
			sp_cat(buf, n, &len, " psi_io some=%.1fms full=%.1fms",
			       (double)sp_delta(a->io_some_us, b->io_some_us) / 1000.0,
			       (double)sp_delta(a->io_full_us, b->io_full_us) / 1000.0);
		if (have & SP_HAVE_VMSTAT)
			sp_cat(buf, n, &len, " pgmajfault=%llu pswpin=%llu pswpout=%llu",
			       (unsigned long long)sp_delta(a->pgmajfault, b->pgmajfault),
			       (unsigned long long)sp_delta(a->pswpin, b->pswpin),
			       (unsigned long long)sp_delta(a->pswpout, b->pswpout));
		if (!have)
			sp_cat(buf, n, &len, " n/a");
	} else {
		sp_cat(buf, n, &len, " | box n/a");
	}
	return len;
}

/* A callback's name from dladdr's answer: the symbol when dladdr found exactly this address, else
 * "<module basename>+0x<offset>" (a static callback is not in .dynsym, and dladdr would name the
 * nearest exported symbol before it -- the wrong function). */
static inline void sp_name_fn(char *out, size_t n, uintptr_t addr, const char *sname, uintptr_t saddr,
			      const char *fname, uintptr_t fbase)
{
	if (sname && *sname && saddr == addr) {
		snprintf(out, n, "%s", sname);
		return;
	}
	const char *base = fname ? strrchr(fname, '/') : NULL;
	base = base ? base + 1 : fname;
	if (base && *base && fbase && addr >= fbase)
		snprintf(out, n, "%s+0x%llx", base, (unsigned long long)(addr - fbase));
	else
		snprintf(out, n, "0x%llx", (unsigned long long)addr);
}

/* The rate limit: at most `per_sec` lines in one second of the helper's clock. */
struct sp_rate {
	uint64_t window_start_ns;
	uint32_t in_window;
};

static inline bool sp_rate_allow(struct sp_rate *rl, uint64_t now_ns, uint32_t per_sec)
{
	if (now_ns - rl->window_start_ns >= 1000000000ULL) {
		rl->window_start_ns = now_ns;
		rl->in_window = 0;
	}
	if (rl->in_window >= per_sec)
		return false;
	rl->in_window++;
	return true;
}

/* ---------------------------------------------------------------------------------------------- */
/* obs#163: which records get their own line, and the summary of the rest. On a loaded box every
 * graphics iteration is over the bar: at 20 lines/s the log grew by about 19 lines a second and
 * the cap hid the rare records the probe is for. */

#define SP_KINDS 5       /* SP_KIND_* + 1 */
#define SP_LOUD_FACTOR 2 /* a stall of this many bars gets its own line */

/* How long the record's thread was held up: the wall, but a graphics iteration's planned sleep is
 * not a stall, and a late wake is one. */
static inline uint64_t sp_stall_ns(const struct sp_record *r)
{
	const uint64_t wall = sp_delta(r->start_ns, r->end_ns);
	if (r->kind != SP_KIND_GRAPHICS)
		return wall;
	const uint64_t work = sp_delta(r->phase_ns[SP_GR_SLEEP], wall);
	const uint64_t late = r->phase_ns[SP_GR_WAKE_LATE];
	return work > late ? work : late;
}

static inline bool sp_loud(const struct sp_record *r, uint64_t bar_ns)
{
	if (r->kind == SP_KIND_GRAPHICS && r->value[0])
		return true;
	return sp_stall_ns(r) >= SP_LOUD_FACTOR * bar_ns;
}

struct sp_window {
	uint64_t start_ns;
	uint64_t singles; /* records that got their own line */
	uint64_t count[SP_KINDS];
	uint64_t worst_ns[SP_KINDS]; /* over all records of the kind */
	uint64_t quiet_ns[SP_KINDS]; /* of quiet[], 0 = none */
	struct sp_record quiet[SP_KINDS]; /* the worst one that got no line of its own */
};

static inline void sp_window_reset(struct sp_window *w, uint64_t now_ns)
{
	memset(w, 0, sizeof(*w));
	w->start_ns = now_ns;
}

static inline void sp_window_add(struct sp_window *w, const struct sp_record *r, bool logged)
{
	if (r->kind == 0 || r->kind >= SP_KINDS)
		return;
	const uint64_t stall = sp_stall_ns(r);
	w->count[r->kind]++;
	if (stall > w->worst_ns[r->kind])
		w->worst_ns[r->kind] = stall;
	if (logged) {
		w->singles++;
	} else if (stall > w->quiet_ns[r->kind]) {
		w->quiet_ns[r->kind] = stall;
		w->quiet[r->kind] = *r;
	}
}

/* The worst record of `kind` that has no line of its own yet; NULL = none. */
static inline const struct sp_record *sp_window_worst_quiet(const struct sp_window *w, uint32_t kind)
{
	return kind < SP_KINDS && w->quiet_ns[kind] ? &w->quiet[kind] : NULL;
}

/* The window's summary line; 0 and an empty buffer when no record came. */
static inline size_t sp_window_format(char *buf, size_t n, const struct sp_window *w, uint64_t now_ns,
				      uint64_t bar_ns)
{
	static const char *const names[SP_KINDS] = {"", "output_video", "async_tick", "graphics loop",
						    "video output thread"};
	size_t len = 0;
	buf[0] = 0;
	for (uint32_t k = 1; k < SP_KINDS; k++) {
		if (!w->count[k])
			continue;
		if (!len)
			sp_cat(buf, n, &len, "stall-probe: last %.1f s, over %.1f ms: ",
			       (double)sp_delta(w->start_ns, now_ns) / 1e9, sp_ms(bar_ns));
		else
			sp_cat(buf, n, &len, ", ");
		sp_cat(buf, n, &len, "%s %llu (worst %.2fms)", names[k], (unsigned long long)w->count[k],
		       sp_ms(w->worst_ns[k]));
	}
	if (len)
		sp_cat(buf, n, &len, "; %llu logged singly", (unsigned long long)w->singles);
	return len;
}
