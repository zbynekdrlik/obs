//! obs#110 (camera-box#1553, strih-pp 28.11.2026: 'CG-obs' stalled ~100 ms twice and the log could
//! not say where): libobs's stall probe.
//!
//! - `obs-stall-probe-core.h` (the ring, the /proc parsers, the window pick, the line format, the rate
//!   limit) is compiled AS IS into a C harness with -Werror and run: a multi-producer stress of the
//!   lock-free ring, a full ring that drops and counts, the parsers on real file shapes, the window
//!   pick across a wrapped history, every kind's exact line, and getrusage(RUSAGE_THREAD)'s cost.
//! - camera-box's condition (a): the hot threads only read clocks and getrusage, and hand a record
//!   over without a lock. The wiring checks below pin that: each submit comes after the unlock it
//!   follows, cache_video's locked section has no probe call, and the hot header and the submit
//!   function have no log, formatting, file or lock call.
//!
//! tests/stall-probe runs the probe in real libobs (linux-genlock.yml). A C compiler is required:
//! the gate fails loudly without one.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

const CORE: &str = "vendor/obs-studio/libobs/obs-stall-probe-core.h";
const HOT: &str = "vendor/obs-studio/libobs/obs-stall-probe.h";
const PROBE_C: &str = "vendor/obs-studio/libobs/obs-stall-probe.c";
const OBS_SOURCE: &str = "vendor/obs-studio/libobs/obs-source.c";
const OBS_VIDEO: &str = "vendor/obs-studio/libobs/obs-video.c";
const VIDEO_IO: &str = "vendor/obs-studio/libobs/media-io/video-io.c";
const OBS_C: &str = "vendor/obs-studio/libobs/obs.c";
const OS_LINUX: &str = "vendor/obs-studio/libobs/cmake/os-linux.cmake";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("obs#110: read {rel}: {e}"))
}

/// A function, by its signature, through its first top-level closing brace.
fn lift_fn(src: &str, signature: &str) -> String {
    assert_eq!(
        src.matches(signature).count(),
        1,
        "obs#110: `{signature}` must appear exactly once"
    );
    let a = src.find(signature).unwrap();
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#110: `{signature}` does not end"));
    src[a..a + b + 3].to_string()
}

/// Source lines without comment lines.
fn code(text: &str) -> String {
    text.lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with("//") || t.starts_with("/*") || t.starts_with('*'))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

const HARNESS: &str = r#"
#define _GNU_SOURCE
#include <pthread.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <time.h>
#include "obs-stall-probe-core.h"

static struct sp_ring ring;

static uint64_t now_ns(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

/* ---- the stress: 4 producers x 200000 records, one consumer popping meanwhile ---- */
#define PRODUCERS 4
#define PER_PRODUCER 200000
static _Atomic int producers_done;

static void *producer(void *arg)
{
	const uint64_t id = (uint64_t)(uintptr_t)arg;
	for (uint64_t i = 0; i < PER_PRODUCER; i++) {
		struct sp_record r;
		memset(&r, 0, sizeof(r));
		r.kind = SP_KIND_OUTPUT_VIDEO;
		r.value[0] = (id << 32) | i;
		r.value[1] = ~r.value[0];
		r.phase_ns[7] = r.value[0] * 3u;
		sp_ring_push(&ring, &r);
	}
	atomic_fetch_add(&producers_done, 1);
	return NULL;
}

static int cmp_u64(const void *x, const void *y)
{
	const uint64_t a = *(const uint64_t *)x, b = *(const uint64_t *)y;
	return a < b ? -1 : a > b;
}

int main(void)
{
	/* ---- RING: a full ring drops and counts, the rest comes back in order ---- */
	sp_ring_init(&ring);
	int ok = 0;
	for (int i = 0; i < SP_RING_CAP + 3; i++) {
		struct sp_record r = {0};
		r.value[0] = (uint64_t)i;
		ok += sp_ring_push(&ring, &r) ? 1 : 0;
	}
	struct sp_record out;
	int popped = 0, in_order = 1;
	while (sp_ring_pop(&ring, &out)) {
		if (out.value[0] != (uint64_t)popped)
			in_order = 0;
		popped++;
	}
	printf("RING pushed=%d dropped=%llu popped=%d in_order=%d pushed_count=%llu\n", ok,
	       (unsigned long long)atomic_load(&ring.dropped), popped, in_order,
	       (unsigned long long)atomic_load(&ring.pushed));
	struct sp_record again = {0};
	again.value[0] = 77;
	const int pushed_after = sp_ring_push(&ring, &again);
	const int got_after = sp_ring_pop(&ring, &out) && out.value[0] == 77;
	printf("RING_REUSE pushed=%d got=%d empty=%d\n", pushed_after, got_after, !sp_ring_pop(&ring, &out));

	/* ---- STRESS ---- */
	sp_ring_init(&ring);
	pthread_t th[PRODUCERS];
	for (uintptr_t p = 0; p < PRODUCERS; p++)
		pthread_create(&th[p], NULL, producer, (void *)p);
	uint64_t next[PRODUCERS] = {0};
	uint64_t got = 0, corrupt = 0, reordered = 0;
	for (;;) {
		const int done = atomic_load(&producers_done) == PRODUCERS;
		while (sp_ring_pop(&ring, &out)) {
			const uint64_t id = out.value[0] >> 32, seq = out.value[0] & 0xffffffffu;
			if (id >= PRODUCERS || out.value[1] != ~out.value[0] || out.phase_ns[7] != out.value[0] * 3u) {
				corrupt++;
				continue;
			}
			if (seq < next[id])
				reordered++;
			next[id] = seq + 1;
			got++;
		}
		if (done && !sp_ring_pop(&ring, &out))
			break;
	}
	for (int p = 0; p < PRODUCERS; p++)
		pthread_join(th[p], NULL);
	const uint64_t dropped = atomic_load(&ring.dropped), pushed = atomic_load(&ring.pushed);
	printf("STRESS total=%d accounted=%d corrupt=%llu reordered=%llu pushed_matches=%d\n",
	       PRODUCERS * PER_PRODUCER, (int)(got + dropped == (uint64_t)PRODUCERS * PER_PRODUCER),
	       (unsigned long long)corrupt, (unsigned long long)reordered, (int)(pushed == got));

	/* ---- PSI ---- */
	uint64_t some = 0, full = 0;
	unsigned m = sp_parse_psi("some avg10=0.00 avg60=0.12 avg300=0.40 total=12345\n"
				  "full avg10=0.00 avg60=0.00 avg300=0.10 total=678\n", &some, &full);
	printf("PSI mask=%u some=%llu full=%llu\n", m, (unsigned long long)some, (unsigned long long)full);
	some = full = 0;
	m = sp_parse_psi("some avg10=1.00 avg60=0.00 avg300=0.00 total=99\n", &some, &full);
	printf("PSI_CPU mask=%u some=%llu\n", m, (unsigned long long)some);
	m = sp_parse_psi("garbage\nsome avg10=1.00 total=\n", &some, &full);
	printf("PSI_BAD mask=%u\n", m);

	/* ---- VMSTAT ---- */
	uint64_t maj = 0, in = 0, outp = 0;
	m = sp_parse_vmstat("nr_free_pages 1000\npgmajfault_x 5\npswpin 7\npswpout 9\npgfault 100\n"
			    "pgmajfault 42\nswap_ra 1\n", &maj, &in, &outp);
	printf("VMSTAT mask=%u pgmajfault=%llu pswpin=%llu pswpout=%llu\n", m, (unsigned long long)maj,
	       (unsigned long long)in, (unsigned long long)outp);

	/* ---- WINDOW: 100 samples every 100 ns into a 64-slot history (wrapped) ---- */
	static struct sp_history h;
	memset(&h, 0, sizeof(h));
	const struct sp_sample *a, *b;
	printf("WINDOW_EMPTY %d\n", sp_history_window(&h, 0, 0, &a, &b));
	for (uint64_t i = 1; i <= 100; i++) {
		struct sp_sample s = {0};
		s.t_ns = i * 100;
		s.pgmajfault = i;
		sp_history_add(&h, &s);
	}
	sp_history_window(&h, 8050, 8420, &a, &b);
	printf("WINDOW mid a=%llu b=%llu\n", (unsigned long long)a->t_ns, (unsigned long long)b->t_ns);
	sp_history_window(&h, 8000, 8100, &a, &b);
	printf("WINDOW exact a=%llu b=%llu\n", (unsigned long long)a->t_ns, (unsigned long long)b->t_ns);
	sp_history_window(&h, 10, 20, &a, &b);
	printf("WINDOW before a=%llu b=%llu\n", (unsigned long long)a->t_ns, (unsigned long long)b->t_ns);
	sp_history_window(&h, 9950, 20000, &a, &b);
	printf("WINDOW after a=%llu b=%llu\n", (unsigned long long)a->t_ns, (unsigned long long)b->t_ns);

	/* ---- FORMAT ---- */
	struct sp_sample sa = {0}, sb = {0};
	sa.t_ns = 1000000000ULL;
	sb.t_ns = 1200000000ULL;
	sa.have = sb.have = SP_HAVE_PSI_MEM | SP_HAVE_PSI_CPU | SP_HAVE_PSI_IO | SP_HAVE_VMSTAT;
	sa.mem_some_us = 100;
	sb.mem_some_us = 12100;
	sa.mem_full_us = 50;
	sb.mem_full_us = 8050;
	sb.cpu_some_us = 1500;
	sb.io_some_us = 300;
	sb.io_full_us = 200;
	sa.pgmajfault = 10;
	sb.pgmajfault = 13;
	sb.pswpin = 40;
	char line[1024];

	struct sp_record r = {0};
	r.kind = SP_KIND_OUTPUT_VIDEO;
	r.start_ns = 1050000000ULL;
	r.end_ns = 1149060000ULL;
	r.phase_ns[SP_OV_LOCK_WAIT] = 97800000;
	r.phase_ns[SP_OV_LOCKED] = 200000;
	r.phase_ns[SP_OV_COPY] = 1060000;
	r.phase_ns[SP_OV_QUEUE] = 0;
	r.value[0] = ((uint64_t)1920 << 32) | 1080;
	r.flags = SP_RECORD_HAS_RUSAGE;
	r.ru.utime_us = 900;
	r.ru.stime_us = 300;
	r.ru.minflt = 120;
	r.ru.majflt = 3;
	r.ru.nvcsw = 1;
	sp_record_set_name(&r, "CG-obs");
	sp_format(line, sizeof(line), &r, "11:41:32.875", NULL, &sa, &sb);
	printf("FMT_OV %s\n", line);

	r.value[0] = 0;
	r.value[1] = 1;
	r.flags = 0;
	sp_format(line, sizeof(line), &r, "11:41:32.875", NULL, NULL, NULL);
	printf("FMT_OV2 %s\n", line);

	struct sp_record t = {0};
	t.kind = SP_KIND_ASYNC_TICK;
	t.start_ns = 1050000000ULL;
	t.end_ns = 1158000000ULL;
	t.phase_ns[SP_AT_LOCK_WAIT] = 99000000;
	t.phase_ns[SP_AT_LOCKED] = 9000000;
	sp_record_set_name(&t, "CG-obs");
	sa.have = sb.have = 0;
	sp_format(line, sizeof(line), &t, "11:41:32.875", NULL, &sa, &sb);
	printf("FMT_AT %s\n", line);

	struct sp_record g = {0};
	g.kind = SP_KIND_GRAPHICS;
	g.start_ns = 1000000000ULL;
	g.end_ns = 1125000000ULL;
	for (int i = 0; i < 8; i++)
		g.phase_ns[i] = (uint64_t)(i + 1) * 1000000ULL;
	g.value[0] = 3;
	sp_format(line, sizeof(line), &g, "12:44:02.600", NULL, NULL, NULL);
	printf("FMT_GR %s\n", line);

	struct sp_record v = {0};
	v.kind = SP_KIND_VIDEO_OUT;
	v.start_ns = 1000000000ULL;
	v.end_ns = 1040000000ULL;
	v.phase_ns[SP_VO_CALLBACKS] = 39900000;
	v.phase_ns[SP_VO_SLOWEST] = 39000000;
	v.value[0] = 2;
	sp_format(line, sizeof(line), &v, "12:44:02.600", "jxs_raw_video", NULL, NULL);
	printf("FMT_VO %s\n", line);
	sp_format(line, sizeof(line), &v, "12:44:02.600", NULL, NULL, NULL);
	printf("FMT_VO2 %s\n", line);

	/* a short buffer truncates, never overruns */
	char small[40];
	memset(small, 'X', sizeof(small));
	const size_t len = sp_format(small, 32, &g, "12:44:02.600", NULL, NULL, NULL);
	printf("FMT_SMALL len=%zu nul=%d tail=%c\n", len, small[31] == 0, small[35]);

	/* ---- NAME: bounded copy ---- */
	struct sp_record nr = {0};
	sp_record_set_name(&nr, "0123456789012345678901234567890123456789012345678901234567890123");
	printf("NAME len=%zu\n", strlen(nr.name));
	sp_record_set_name(&nr, NULL);
	printf("NAME_NULL len=%zu\n", strlen(nr.name));

	/* ---- RATE ---- */
	struct sp_rate rl = {0};
	int allowed = 0;
	for (int i = 0; i < 25; i++)
		allowed += sp_rate_allow(&rl, 5000000000ULL + (uint64_t)i, 20);
	const int next_second = sp_rate_allow(&rl, 6000000001ULL, 20);
	printf("RATE allowed=%d next_second=%d\n", allowed, next_second);

	/* ---- a drop-cap drop, and a graphics iteration's off_cpu without its planned sleep ---- */
	struct sp_record d = {0};
	d.kind = SP_KIND_OUTPUT_VIDEO;
	d.start_ns = 0;
	d.end_ns = 30000000ULL;
	d.value[0] = 0;
	d.value[1] = SP_OV_DROPPED_CAP;
	sp_record_set_name(&d, "CG-obs");
	sp_format(line, sizeof(line), &d, "11:41:32.875", NULL, NULL, NULL);
	printf("FMT_DROP %s\n", line);
	struct sp_record gs = {0};
	gs.kind = SP_KIND_GRAPHICS;
	gs.start_ns = 0;
	gs.end_ns = 33000000ULL;
	gs.phase_ns[SP_GR_SLEEP] = 30000000ULL;
	gs.flags = SP_RECORD_HAS_RUSAGE;
	gs.ru.utime_us = 1000;
	sp_format(line, sizeof(line), &gs, "12:44:02.600", NULL, NULL, NULL);
	printf("FMT_GR_SLEEP %s\n", strstr(line, "off_cpu="));

	/* ---- the slowest callback's name ---- */
	char fn[128];
	sp_name_fn(fn, sizeof(fn), 0x5000, "jxs_raw_video", 0x5000, "/opt/obs/lib/obs-plugins/distroav.so", 0x1000);
	printf("FN exact=%s", fn);
	sp_name_fn(fn, sizeof(fn), 0x5040, "obs_output_create", 0x4f00, "/opt/obs/lib/obs-plugins/distroav.so", 0x1000);
	printf(" static=%s", fn);
	sp_name_fn(fn, sizeof(fn), 0x5040, NULL, 0, "/opt/obs/lib/libobs.so.30", 0x1000);
	printf(" nosym=%s", fn);
	sp_name_fn(fn, sizeof(fn), 0x5040, NULL, 0, NULL, 0);
	printf(" none=%s\n", fn);

	/* ---- COST: getrusage(RUSAGE_THREAD), the hot threads' only syscall ---- */
	static uint64_t c[2000];
	struct rusage ru;
	for (int i = 0; i < 2000; i++) {
		const uint64_t t0 = now_ns();
		getrusage(RUSAGE_THREAD, &ru);
		c[i] = now_ns() - t0;
	}
	qsort(c, 2000, sizeof(c[0]), cmp_u64);
	printf("COST p50_ns=%llu p99_ns=%llu\n", (unsigned long long)c[1000], (unsigned long long)c[1980]);
	return 0;
}
"#;

fn run_harness() -> &'static Vec<String> {
    static TRACE: OnceLock<Vec<String>> = OnceLock::new();
    TRACE.get_or_init(build_and_run)
}

fn build_and_run() -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("stall-probe-core-110-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("obs#110: scratch dir");
    let c = dir.join("harness.c");
    let bin = dir.join("harness");
    fs::write(&c, HARNESS).expect("obs#110: write harness");
    let inc = repo().join("vendor/obs-studio/libobs");
    let out = Command::new("cc")
        .args([
            "-std=gnu17",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Werror",
        ])
        .arg("-Wno-format-nonliteral")
        .arg("-I")
        .arg(&inc)
        .arg(&c)
        .arg("-pthread")
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#110: a C compiler (cc) is required -- this gate never skips");
    let compiled = out.status.success();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let run = if compiled {
        Some(
            Command::new(&bin)
                .output()
                .expect("obs#110: run the harness"),
        )
    } else {
        None
    };
    let _ = fs::remove_dir_all(&dir);
    assert!(compiled, "obs#110: the harness does not compile:\n{stderr}");
    let run = run.unwrap();
    assert!(run.status.success(), "obs#110: the harness failed");
    String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn line(prefix: &str) -> String {
    run_harness()
        .iter()
        .find(|l| l.starts_with(&format!("{prefix} ")))
        .unwrap_or_else(|| panic!("obs#110: no `{prefix}` line in {:?}", run_harness()))
        .clone()
}

#[test]
fn a_full_ring_drops_and_counts_and_never_blocks_110() {
    assert_eq!(
        line("RING"),
        "RING pushed=256 dropped=3 popped=256 in_order=1 pushed_count=256"
    );
    assert_eq!(line("RING_REUSE"), "RING_REUSE pushed=1 got=1 empty=1");
}

#[test]
fn four_producers_lose_nothing_uncounted_and_corrupt_nothing_110() {
    assert_eq!(
        line("STRESS"),
        "STRESS total=800000 accounted=1 corrupt=0 reordered=0 pushed_matches=1"
    );
}

#[test]
fn the_proc_parsers_read_psi_and_vmstat_110() {
    assert_eq!(line("PSI"), "PSI mask=3 some=12345 full=678");
    assert_eq!(line("PSI_CPU"), "PSI_CPU mask=1 some=99");
    assert_eq!(line("PSI_BAD"), "PSI_BAD mask=0");
    assert_eq!(
        line("VMSTAT"),
        "VMSTAT mask=7 pgmajfault=42 pswpin=7 pswpout=9"
    );
}

#[test]
fn the_box_window_brackets_the_record_in_a_wrapped_history_110() {
    assert_eq!(line("WINDOW_EMPTY"), "WINDOW_EMPTY 0");
    assert_eq!(line("WINDOW mid"), "WINDOW mid a=8000 b=8500");
    assert_eq!(line("WINDOW exact"), "WINDOW exact a=8000 b=8100");
    // only the last 64 samples are held: 3700..10000
    assert_eq!(line("WINDOW before"), "WINDOW before a=3700 b=3700");
    assert_eq!(line("WINDOW after"), "WINDOW after a=9900 b=10000");
}

#[test]
fn every_kind_logs_its_phases_rusage_and_box_deltas_110() {
    assert_eq!(
        line("FMT_OV"),
        "FMT_OV stall-probe: output_video 'CG-obs' at 11:41:32.875 wall=99.06ms lock_wait=97.80ms \
         locked=0.20ms alloc=1920x1080 copy=1.06ms queue=0.00ms | thread cpu=1.20ms (user 0.90 sys 0.30) \
         off_cpu=97.86ms minflt=120 majflt=3 nvcsw=1 nivcsw=0 | box -0.05s..+0.05s: psi_mem some=12.0ms \
         full=8.0ms psi_cpu some=1.5ms psi_io some=0.3ms full=0.2ms pgmajfault=3 pswpin=40 pswpout=0"
    );
    assert_eq!(
        line("FMT_OV2"),
        "FMT_OV2 stall-probe: output_video 'CG-obs' at 11:41:32.875 wall=99.06ms lock_wait=97.80ms \
         locked=0.20ms alloc=reused cache_freed=format copy=1.06ms queue=0.00ms | box n/a"
    );
    assert_eq!(
        line("FMT_AT"),
        "FMT_AT stall-probe: async_tick 'CG-obs' at 11:41:32.875 wall=108.00ms lock_wait=99.00ms \
         locked=9.00ms | box -0.05s..+0.04s: n/a"
    );
    assert_eq!(
        line("FMT_GR"),
        "FMT_GR stall-probe: graphics loop at 12:44:02.600 wall=125.00ms lagged=3 begin=1.00ms \
         tick=2.00ms output=3.00ms drm=4.00ms displays=5.00ms tasks=6.00ms sleep=7.00ms \
         past_deadline=8.00ms display=none make_current=0.00ms resize=0.00ms draw=0.00ms swap=0.00ms \
         ctx=0.00ms | box n/a"
    );
    assert_eq!(
        line("FMT_VO"),
        "FMT_VO stall-probe: video output thread at 12:44:02.600 wall=40.00ms callbacks=2 (39.90ms) \
         slowest=jxs_raw_video 39.00ms | box n/a"
    );
    assert!(line("FMT_VO2").contains(" slowest=? 39.00ms"));
    assert_eq!(line("FMT_SMALL"), "FMT_SMALL len=31 nul=1 tail=X");
}

#[test]
fn a_drop_cap_drop_and_a_planned_sleep_are_not_misread_110() {
    assert_eq!(
        line("FMT_DROP"),
        "FMT_DROP stall-probe: output_video 'CG-obs' at 11:41:32.875 wall=30.00ms lock_wait=0.00ms \
         locked=0.00ms dropped=cap copy=0.00ms queue=0.00ms | box n/a"
    );
    // 33 ms iteration, 30 ms of it the planned sleep, 1 ms on CPU: off_cpu is 2 ms, not 32
    assert!(
        line("FMT_GR_SLEEP").starts_with("FMT_GR_SLEEP off_cpu=2.00ms "),
        "{}",
        line("FMT_GR_SLEEP")
    );
}

/// A static callback is not in .dynsym: dladdr's nearest exported symbol would name the wrong
/// function, so only an exact address match names a symbol; else module+offset.
#[test]
fn the_slowest_callback_is_named_only_when_dladdr_is_exact_110() {
    assert_eq!(
        line("FN"),
        "FN exact=jxs_raw_video static=distroav.so+0x4040 nosym=libobs.so.30+0x4040 none=0x5040"
    );
}

#[test]
fn names_are_bounded_and_the_log_is_rate_limited_110() {
    assert_eq!(line("NAME"), "NAME len=47");
    assert_eq!(line("NAME_NULL"), "NAME_NULL len=0");
    assert_eq!(line("RATE"), "RATE allowed=20 next_second=1");
}

/// camera-box's condition: getrusage(RUSAGE_THREAD) on the hot threads only if its cost is
/// negligible. One call per span (two for a slow one) against a 16.7-33 ms frame: the median must
/// stay under 20 us (measured ~0.5 us on dev1; the probe also logs it at start on each box).
#[test]
fn getrusage_thread_costs_microseconds_110() {
    let l = line("COST");
    let p50: u64 = l
        .split("p50_ns=")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .expect("obs#110: COST p50_ns");
    eprintln!("obs#110: {l}");
    assert!(
        p50 < 20_000,
        "obs#110: getrusage(RUSAGE_THREAD) p50 {p50} ns"
    );
}

/// Condition (a): the hot header and the submit path never log, format, open a file or lock.
#[test]
fn the_hot_path_never_logs_formats_or_locks_110() {
    let hot = code(&read(HOT));
    let submit = code(&lift_fn(
        &read(PROBE_C),
        "void obs_stall_probe_submit(struct sp_record *rec, const struct sp_span *span, uint64_t end_ns)\n{",
    ));
    for (what, text) in [
        ("obs-stall-probe.h", &hot),
        ("obs_stall_probe_submit", &submit),
    ] {
        for banned in [
            "blog(",
            "printf(",
            "sp_format(",
            "fopen(",
            "open(",
            "read(",
            "pthread_mutex",
            "os_event",
            "malloc(",
            "bmalloc(",
        ] {
            assert!(
                !text.contains(banned),
                "obs#110: {what} must not call `{banned}` (the hot threads hand records over only)"
            );
        }
    }
    assert!(submit.contains("sp_ring_push(&sp_ring, rec);"));

    // the probe blocks inserted at the hot sites (every `#if defined(__linux__)` block that
    // touches the probe) call no log, format, file, lock or allocation either
    for file in [OBS_SOURCE, OBS_VIDEO, VIDEO_IO] {
        let text = read(file);
        let lines: Vec<&str> = text.lines().collect();
        let mut blocks = 0;
        for i in 0..lines.len() {
            let t = lines[i].trim_start();
            if !(t.starts_with("#if") && t.contains("__linux__")) {
                continue;
            }
            // the whole block to its matching #endif (nested #if/#endif counted)
            let mut depth = 0;
            let mut j = i;
            while j < lines.len() {
                let u = lines[j].trim_start();
                if u.starts_with("#if") {
                    depth += 1;
                } else if u.starts_with("#endif") {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            let block = code(&lines[i..j.min(lines.len())].join("\n"));
            let probe = [
                "sp_span",
                "sp_record",
                "stall_probe",
                "sp_t0",
                "sp_cb_",
                "SP_MARK",
            ];
            if !probe.iter().any(|p| block.contains(p)) {
                continue;
            }
            blocks += 1;
            for banned in [
                "blog(",
                "printf(",
                "sp_format(",
                "fopen(",
                "pthread_mutex_lock",
                "os_event",
                "malloc(",
                "bmalloc(",
                "dladdr(",
            ] {
                assert!(
                    !block.contains(banned),
                    "obs#110: a probe block in {file} calls `{banned}`:\n{block}"
                );
            }
        }
        assert!(
            blocks >= 2,
            "obs#110: {file} has its probe blocks ({blocks})"
        );
    }
}

/// cache_video's async_mutex section reads clocks only; the record is built and pushed after both
/// locks of obs_source_output_video_internal are released.
#[test]
fn output_video_submits_after_both_unlocks_110() {
    let src = read(OBS_SOURCE);
    let cache = code(&lift_fn(
        &src,
        "static inline struct obs_source_frame *cache_video(struct obs_source *source, const struct obs_source_frame *frame,",
    ));
    for banned in [
        "obs_stall_probe_submit",
        "sp_span_begin",
        "getrusage",
        "blog(",
    ] {
        assert!(
            !cache.contains(banned),
            "obs#110: cache_video must not call `{banned}`"
        );
    }
    let c = squash(&cache);
    assert_eq!(
        c.matches("pthread_mutex_lock(&source->async_mutex); CV_STAMP(times->locked_ns);")
            .count(),
        1
    );
    assert_eq!(
        c.matches("pthread_mutex_unlock(&source->async_mutex); CV_STAMP(times->unlocked_ns);")
            .count(),
        2,
        "obs#110: both unlocks of cache_video (drop-cap drain + normal) stamp unlocked_ns"
    );

    let ov = code(&lift_fn(
        &src,
        "static void obs_source_output_video_internal(obs_source_t *source, const struct obs_source_frame *frame)\n{",
    ));
    let begin = ov
        .find("sp_span_begin(&sp_span);")
        .expect("obs#110: span begin");
    let cache_call = ov
        .find("cache_video(source, frame, &cv_times);")
        .expect("obs#110: cache_video call");
    let last_unlock = ov
        .rfind("pthread_mutex_unlock(&source->async_mutex);")
        .unwrap();
    let submit = ov
        .find("obs_stall_probe_submit(&rec, &sp_span, iv797_t3);")
        .expect("obs#110: output_video submit");
    assert!(begin < cache_call && last_unlock < submit);
    assert_eq!(ov.matches("obs_stall_probe_submit(").count(), 1);

    let tick = code(&lift_fn(
        &src,
        "static void async_tick(obs_source_t *source)\n{",
    ));
    let unlock = tick
        .find("pthread_mutex_unlock(&source->async_mutex);")
        .unwrap();
    let at_submit = tick
        .find("obs_stall_probe_submit(&rec, &span, sp_t2);")
        .expect("obs#110: async_tick submit");
    assert!(unlock < at_submit);
    assert!(squash(&tick).contains(
        "const uint64_t sp_t0 = os_gettime_ns(); #endif pthread_mutex_lock(&source->async_mutex); \
         #if defined(__linux__) const uint64_t sp_t1 = os_gettime_ns();"
    ));
}

/// The graphics loop marks every phase once and submits once, after video_sleep; the video output
/// thread submits after input_mutex is released; obs_startup starts the probe and obs_shutdown
/// stops it after the video threads are joined; the module is built on Linux.
#[test]
fn the_graphics_loop_video_output_and_lifecycle_are_wired_110() {
    let video = read(OBS_VIDEO);
    let lp = code(&lift_fn(
        &video,
        "bool obs_graphics_thread_loop(struct obs_graphics_context *context)\n{",
    ));
    for i in 0..=6 {
        assert_eq!(
            lp.matches(&format!("SP_MARK({i});")).count(),
            1,
            "obs#110: SP_MARK({i}) once"
        );
    }
    let sleep = lp
        .find("video_sleep(&obs->video, &obs->video.video_time, context->interval);")
        .unwrap();
    let submit = lp
        .find("obs_stall_probe_submit(&rec, &sp_span, sp_mark[6]);")
        .expect("obs#110: graphics submit");
    assert!(sleep < submit);
    assert!(squash(&lp).contains(
        "if (bar != UINT64_MAX && (work >= bar || stall_probe_wake_late_ns >= bar || stall_probe_sleep_count > 1))"
    ));
    let vs = code(&lift_fn(
        &video,
        "static inline void video_sleep(struct obs_core_video *video, uint64_t *p_time, uint64_t interval_ns)\n{",
    ));
    assert!(vs.contains("stall_probe_wake_late_ns = woke > t ? woke - t : 0;"));
    assert!(vs.contains("stall_probe_sleep_count = count;"));

    let vio = code(&read(VIDEO_IO));
    let unlock = vio
        .find(
            "pthread_mutex_unlock(&video->input_mutex);\n\n#if defined(__linux__)\n\tif (sp_cb_end",
        )
        .expect("obs#110: video output submit block right after the input_mutex unlock");
    let vsubmit = vio
        .find("obs_stall_probe_submit(&rec, &sp_span, sp_cb_end);")
        .unwrap();
    assert!(unlock < vsubmit);

    let obs = code(&read(OBS_C));
    assert_eq!(obs.matches("obs_stall_probe_start();").count(), 1);
    let free_video = obs.find("obs_free_video();").unwrap();
    let stop = obs.find("obs_stall_probe_stop();").expect("obs#110: stop");
    assert!(
        free_video < stop,
        "obs#110: stop after the video threads are joined"
    );

    let cm = read(OS_LINUX);
    assert!(cm.contains("obs-stall-probe.c"));
    // the core header is compiled as is by this test; it must not pull in libobs
    let core = code(&read(CORE));
    assert!(!core.contains("#include \"util/") && !core.contains("#include \"obs"));
}
