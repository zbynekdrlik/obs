/*
 * obs#110 (camera-box#1553): the stall probe's helper thread. Linux only (cmake/os-linux.cmake).
 *
 * The hot threads push sp_records (obs-stall-probe.h); this thread, every SP_PERIOD_MS:
 * 1. drains the ring (every record drained was pushed before step 2, so its end is before the
 *    sample taken there);
 * 2. samples /proc/pressure/{memory,cpu,io} and /proc/vmstat into the history;
 * 3. logs each loud record (sp_loud: a lagged tick, or a stall of twice the bar) with the box
 *    deltas over its window, at most SP_LINES_PER_SEC lines a second (the rest counted, never
 *    logged).
 * Every 5 s it logs how many records of each kind came, and the worst one of
 * each kind that got no line of its own (obs#163).
 * Every 60 s it logs the drop / rate-limit counts when either grew. It is the only thread that
 * reads /proc, formats or writes the log for the probe.
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE /* dladdr, Dl_info, RUSAGE_THREAD */
#endif
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

#include "obs-stall-probe.h"
#include "util/base.h"
#include "util/threading.h"

#define SP_PERIOD_MS 100
#define SP_LINES_PER_SEC 20
#define SP_DEFAULT_SLOW_MS 20
#define SP_SUMMARY_NS (60ULL * 1000000000ULL)
#define SP_WINDOW_NS (5ULL * 1000000000ULL)
#define SP_COST_CALLS 2000

_Atomic uint64_t obs_stall_probe_slow_ns = UINT64_MAX;

static struct sp_ring sp_ring;
static struct sp_history sp_hist;
static pthread_t sp_thread;
static os_event_t *sp_stop_event;
static bool sp_running;
static uint64_t sp_rate_limited;

static inline uint64_t sp_tv_us(const struct timeval *tv)
{
	return (uint64_t)tv->tv_sec * 1000000ULL + (uint64_t)tv->tv_usec;
}

static inline uint64_t sp_u_delta(long a, long b)
{
	return b >= a ? (uint64_t)(b - a) : 0;
}

void obs_stall_probe_submit(struct sp_record *rec, const struct sp_span *span, uint64_t end_ns)
{
	rec->start_ns = span->t0;
	rec->end_ns = end_ns;
	rec->flags = 0;
	if (span->ru_ok) {
		struct rusage ru1;
		if (getrusage(RUSAGE_THREAD, &ru1) == 0) {
			const struct rusage *ru0 = &span->ru0;
			const uint64_t u0 = sp_tv_us(&ru0->ru_utime), u1 = sp_tv_us(&ru1.ru_utime);
			const uint64_t s0 = sp_tv_us(&ru0->ru_stime), s1 = sp_tv_us(&ru1.ru_stime);
			rec->ru.utime_us = u1 >= u0 ? u1 - u0 : 0;
			rec->ru.stime_us = s1 >= s0 ? s1 - s0 : 0;
			rec->ru.minflt = sp_u_delta(ru0->ru_minflt, ru1.ru_minflt);
			rec->ru.majflt = sp_u_delta(ru0->ru_majflt, ru1.ru_majflt);
			rec->ru.nvcsw = sp_u_delta(ru0->ru_nvcsw, ru1.ru_nvcsw);
			rec->ru.nivcsw = sp_u_delta(ru0->ru_nivcsw, ru1.ru_nivcsw);
			rec->flags |= SP_RECORD_HAS_RUSAGE;
		}
	}
	sp_ring_push(&sp_ring, rec);
}

void obs_stall_probe_counts(uint64_t *pushed, uint64_t *dropped)
{
	*pushed = atomic_load_explicit(&sp_ring.pushed, memory_order_relaxed);
	*dropped = atomic_load_explicit(&sp_ring.dropped, memory_order_relaxed);
}

/* A whole small /proc file into buf (NUL-terminated). false when it cannot be read. */
static bool sp_read_file(const char *path, char *buf, size_t n)
{
	const int fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return false;
	size_t len = 0;
	while (len < n - 1) {
		const ssize_t r = read(fd, buf + len, n - 1 - len);
		if (r < 0) {
			if (errno == EINTR)
				continue;
			close(fd);
			return false;
		}
		if (r == 0)
			break;
		len += (size_t)r;
	}
	close(fd);
	buf[len] = 0;
	return true;
}

static void sp_take_sample(struct sp_sample *s)
{
	static char buf[16384]; /* /proc/vmstat is ~5 KB; helper thread only */
	memset(s, 0, sizeof(*s));
	s->t_ns = os_gettime_ns();
	if (sp_read_file("/proc/pressure/memory", buf, sizeof(buf)) &&
	    sp_parse_psi(buf, &s->mem_some_us, &s->mem_full_us) == 3u)
		s->have |= SP_HAVE_PSI_MEM;
	uint64_t cpu_full = 0;
	if (sp_read_file("/proc/pressure/cpu", buf, sizeof(buf)) && (sp_parse_psi(buf, &s->cpu_some_us, &cpu_full) & 1u))
		s->have |= SP_HAVE_PSI_CPU;
	if (sp_read_file("/proc/pressure/io", buf, sizeof(buf)) &&
	    sp_parse_psi(buf, &s->io_some_us, &s->io_full_us) == 3u)
		s->have |= SP_HAVE_PSI_IO;
	if (sp_read_file("/proc/vmstat", buf, sizeof(buf)) &&
	    sp_parse_vmstat(buf, &s->pgmajfault, &s->pswpin, &s->pswpout) == 7u)
		s->have |= SP_HAVE_VMSTAT;
}

/* A monotonic stamp as local wall time "HH:MM:SS.mmm" (the OBS log's own clock). */
static void sp_clock_str(uint64_t mono_ns, char *out, size_t n)
{
	struct timespec rt;
	clock_gettime(CLOCK_REALTIME, &rt);
	const uint64_t now_mono = os_gettime_ns();
	const uint64_t back = now_mono > mono_ns ? now_mono - mono_ns : 0;
	int64_t real_ns = (int64_t)rt.tv_sec * 1000000000LL + rt.tv_nsec - (int64_t)back;
	const time_t sec = (time_t)(real_ns / 1000000000LL);
	const int ms = (int)((real_ns % 1000000000LL) / 1000000LL);
	struct tm tm;
	localtime_r(&sec, &tm);
	snprintf(out, n, "%02d:%02d:%02d.%03d", tm.tm_hour, tm.tm_min, tm.tm_sec, ms);
}

static void sp_log_line(const struct sp_record *r)
{
	char clock[32];
	sp_clock_str(r->start_ns, clock, sizeof(clock));
	char fn[256] = "";
	Dl_info info;
	if (r->kind == SP_KIND_VIDEO_OUT && r->value[1]) {
		const uintptr_t addr = (uintptr_t)r->value[1];
		if (dladdr((void *)addr, &info))
			sp_name_fn(fn, sizeof(fn), addr, info.dli_sname, (uintptr_t)info.dli_saddr, info.dli_fname,
				   (uintptr_t)info.dli_fbase);
		else
			sp_name_fn(fn, sizeof(fn), addr, NULL, 0, NULL, 0);
	}
	const struct sp_sample *a = NULL, *b = NULL;
	if (!sp_history_window(&sp_hist, r->start_ns, r->end_ns, &a, &b))
		a = b = NULL;
	char line[1024];
	sp_format(line, sizeof(line), r, clock, fn, a, b);
	blog(LOG_INFO, "%s", line);
}

/* A loud record's own line, at most SP_LINES_PER_SEC. false = over the cap, no line. */
static bool sp_log_record(const struct sp_record *r, struct sp_rate *rate)
{
	if (!sp_rate_allow(rate, os_gettime_ns(), SP_LINES_PER_SEC)) {
		sp_rate_limited++;
		return false;
	}
	sp_log_line(r);
	return true;
}

/* obs#163: the window's counts, then the worst record of each kind that got no line of its own.
 * The box history holds more than a window, so that record's box deltas are still there. */
static void sp_log_window(const struct sp_window *w, uint64_t now, uint64_t slow_ns)
{
	char line[512];
	if (!sp_window_format(line, sizeof(line), w, now, slow_ns))
		return;
	blog(LOG_INFO, "%s", line);
	for (uint32_t kind = 1; kind < SP_KINDS; kind++) {
		const struct sp_record *worst = sp_window_worst_quiet(w, kind);
		if (worst)
			sp_log_line(worst);
	}
}

static int cmp_u64(const void *x, const void *y)
{
	const uint64_t a = *(const uint64_t *)x, b = *(const uint64_t *)y;
	return a < b ? -1 : a > b;
}

/* getrusage(RUSAGE_THREAD)'s own cost on this box, logged at start: the hot threads pay it once
 * per span (twice for a slow one). */
static void sp_log_cost(uint64_t slow_ns, uint32_t have)
{
	static uint64_t t[SP_COST_CALLS];
	struct rusage ru;
	for (int i = 0; i < SP_COST_CALLS; i++) {
		const uint64_t a = os_gettime_ns();
		getrusage(RUSAGE_THREAD, &ru);
		t[i] = os_gettime_ns() - a;
	}
	qsort(t, SP_COST_CALLS, sizeof(t[0]), cmp_u64);
	blog(LOG_INFO,
	     "stall-probe: started (obs#110): slow >= %.1f ms, queue %d, sample every %d ms, max %d lines/s; "
	     "getrusage(RUSAGE_THREAD) p50 %.2f us p99 %.2f us max %.2f us over %d calls; psi mem=%s cpu=%s io=%s "
	     "vmstat=%s",
	     (double)slow_ns / 1e6, SP_RING_CAP, SP_PERIOD_MS, SP_LINES_PER_SEC, (double)t[SP_COST_CALLS / 2] / 1000.0,
	     (double)t[SP_COST_CALLS * 99 / 100] / 1000.0, (double)t[SP_COST_CALLS - 1] / 1000.0, SP_COST_CALLS,
	     (have & SP_HAVE_PSI_MEM) ? "yes" : "no", (have & SP_HAVE_PSI_CPU) ? "yes" : "no",
	     (have & SP_HAVE_PSI_IO) ? "yes" : "no", (have & SP_HAVE_VMSTAT) ? "yes" : "no");
}

static void *sp_thread_main(void *arg)
{
	const uint64_t slow_ns = *(uint64_t *)arg;
	free(arg);
	os_set_thread_name("stall-probe");

	struct sp_sample s;
	sp_take_sample(&s);
	sp_history_add(&sp_hist, &s);
	sp_log_cost(slow_ns, s.have);

	/* hot threads submit from here on */
	atomic_store_explicit(&obs_stall_probe_slow_ns, slow_ns, memory_order_relaxed);

	struct sp_rate rate = {0};
	uint64_t last_summary = os_gettime_ns();
	uint64_t summary_dropped = 0, summary_limited = 0;
	static struct sp_record batch[SP_RING_CAP];
	static struct sp_window window;
	sp_window_reset(&window, last_summary);

	for (;;) {
		const bool stop = os_event_timedwait(sp_stop_event, SP_PERIOD_MS) == 0;

		size_t got = 0;
		while (got < SP_RING_CAP && sp_ring_pop(&sp_ring, &batch[got]))
			got++;
		sp_take_sample(&s);
		sp_history_add(&sp_hist, &s);
		for (size_t i = 0; i < got; i++) {
			const bool loud = sp_loud(&batch[i], slow_ns);
			const bool logged = loud && sp_log_record(&batch[i], &rate);
			sp_window_add(&window, &batch[i], logged);
		}

		const uint64_t now = os_gettime_ns();
		if (now - window.start_ns >= SP_WINDOW_NS || stop) {
			sp_log_window(&window, now, slow_ns);
			sp_window_reset(&window, now);
		}
		if (now - last_summary >= SP_SUMMARY_NS || stop) {
			uint64_t pushed, dropped;
			obs_stall_probe_counts(&pushed, &dropped);
			if (dropped != summary_dropped || sp_rate_limited != summary_limited || stop)
				blog(LOG_INFO,
				     "stall-probe: %llu slow records, %llu dropped (queue full), %llu not logged "
				     "(over %d lines/s) since start",
				     (unsigned long long)pushed, (unsigned long long)dropped,
				     (unsigned long long)sp_rate_limited, SP_LINES_PER_SEC);
			summary_dropped = dropped;
			summary_limited = sp_rate_limited;
			last_summary = now;
		}
		if (stop)
			break;
	}
	return NULL;
}

bool obs_stall_probe_start(void)
{
	if (sp_running)
		return true;

	uint64_t slow_ms = SP_DEFAULT_SLOW_MS;
	const char *env = getenv("OBS_STALL_PROBE_SLOW_MS");
	if (env && *env) {
		char *end = NULL;
		const unsigned long long v = strtoull(env, &end, 10);
		if (end && *end == 0 && v >= 1 && v <= 1000)
			slow_ms = v;
		else
			blog(LOG_WARNING, "stall-probe: OBS_STALL_PROBE_SLOW_MS='%s' is not 1..1000, using %d", env,
			     SP_DEFAULT_SLOW_MS);
	}

	sp_ring_init(&sp_ring);
	memset(&sp_hist, 0, sizeof(sp_hist));
	sp_rate_limited = 0;
	if (os_event_init(&sp_stop_event, OS_EVENT_TYPE_MANUAL) != 0) {
		blog(LOG_WARNING, "stall-probe: no stop event, the probe is off");
		return false;
	}
	uint64_t *arg = malloc(sizeof(*arg));
	if (!arg) {
		os_event_destroy(sp_stop_event);
		return false;
	}
	*arg = slow_ms * 1000000ULL;
	if (pthread_create(&sp_thread, NULL, sp_thread_main, arg) != 0) {
		free(arg);
		os_event_destroy(sp_stop_event);
		blog(LOG_WARNING, "stall-probe: the helper thread did not start, the probe is off");
		return false;
	}
	sp_running = true;
	return true;
}

void obs_stall_probe_stop(void)
{
	if (!sp_running)
		return;
	atomic_store_explicit(&obs_stall_probe_slow_ns, UINT64_MAX, memory_order_relaxed);
	os_event_signal(sp_stop_event);
	pthread_join(sp_thread, NULL);
	os_event_destroy(sp_stop_event);
	sp_running = false;
}
