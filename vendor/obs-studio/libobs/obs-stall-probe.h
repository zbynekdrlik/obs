/*
 * obs#110 (camera-box#1553): the stall probe's hot-path API. See obs-stall-probe-core.h for the
 * design. Linux only; elsewhere every call is an empty inline and nothing is built.
 *
 * Hot-thread cost per measured span: one getrusage(RUSAGE_THREAD) and one clock read at the start
 * (sp_span_begin), one clock read at the end. Only a span over the slow bar pays a second getrusage
 * and one non-blocking ring push (obs_stall_probe_submit). The probe logs its own measured
 * getrusage cost at start. Never call sp_span_begin/submit while holding async_mutex.
 */
#pragma once

#include <stdbool.h>
#include <stdint.h>

#if defined(__linux__)

#include <sys/resource.h>
/* glibc declares RUSAGE_THREAD only under _GNU_SOURCE, which libobs's translation units do not all
 * set before their first include. Linux's value (include/uapi/linux/resource.h) is 1. */
#ifndef RUSAGE_THREAD
#define RUSAGE_THREAD 1
#endif
#include "obs-stall-probe-core.h"
#include "util/c99defs.h"
#include "util/platform.h"

#ifdef __cplusplus
extern "C" {
#endif

/* The slow bar, nanoseconds. UINT64_MAX while the probe is stopped, so nothing is submitted.
 * Set once by obs_stall_probe_start (OBS_STALL_PROBE_SLOW_MS, default 20). */
EXPORT extern _Atomic uint64_t obs_stall_probe_slow_ns;

struct sp_span {
	uint64_t t0;
	bool ru_ok;
	struct rusage ru0;
};

static inline uint64_t obs_stall_probe_bar(void)
{
	return atomic_load_explicit(&obs_stall_probe_slow_ns, memory_order_relaxed);
}

/* Start a span with a thread rusage reading (getrusage first, so its cost is outside the wall). */
static inline void sp_span_begin(struct sp_span *s)
{
	s->ru_ok = getrusage(RUSAGE_THREAD, &s->ru0) == 0;
	s->t0 = os_gettime_ns();
}

/* Start a span with clocks only (no rusage in its record). */
static inline void sp_span_begin_clock(struct sp_span *s)
{
	s->ru_ok = false;
	s->t0 = os_gettime_ns();
}

/* Fill rec's start/end and (when the span read one) the rusage delta, then push. Non-blocking:
 * a full ring drops the record and counts it. Call only for a span over the bar, never while
 * holding async_mutex. */
EXPORT void obs_stall_probe_submit(struct sp_record *rec, const struct sp_span *span, uint64_t end_ns);

EXPORT bool obs_stall_probe_start(void);
EXPORT void obs_stall_probe_stop(void);

/* pushed / dropped counters (tests) */
EXPORT void obs_stall_probe_counts(uint64_t *pushed, uint64_t *dropped);

#ifdef __cplusplus
}
#endif

#endif
