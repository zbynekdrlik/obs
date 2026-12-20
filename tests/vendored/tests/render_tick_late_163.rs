//! obs#163 (camera-box#1553): a late render tick must not walk off the wall grid.
//!
//! `genlock_next_deadline` aimed at the next grid point after NOW. After a late tick that is one slot
//! past the slot that is due, so the 2 ms clamp pushed the tick forward, 35.3 ms a tick, until it had
//! crossed a whole slot: one skipped frame on every genlocked input (strih-snv, 19.12.2026 15:57:12).
//! It aims at the grid point nearest the due slot now: the ticks after a late one start at once until
//! they have caught up, and every sleep ends on the grid.
//!
//! The harness lifts the shipped function, drives it with a simulated clock and the work times of the
//! strih-snv log, and does what `video_sleep` does with the deadline.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#163: read {rel}: {e}"))
}

/// One function of `src` from `signature` through its closing brace.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#163: `{signature}` not in obs-video.c"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#163: `{signature}` does not end"));
    &src[a..a + b + 3]
}

const HARNESS: &str = r#"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "obs-genlock-grid.h"
#include "obs-genlock-wall-step.h"

#define LOG_INFO 300
#define blog(level, ...) ((void)(level), printf(__VA_ARGS__), printf("\n"))
#define IV 33333333ULL
#define MS 1000000ULL

static uint64_t mono_now;
static int64_t wall_off; /* wall - mono */
static uint64_t os_gettime_ns(void) { return mono_now; }
static uint64_t genlock_wall_ns(void) { return mono_now + (uint64_t)wall_off; }

LIFTED_DEADLINE

static uint64_t tick; /* video_time: the tick that runs now */
static int skipped;   /* lagged frames, as video_sleep counts them */
static bool slept;

/* one graphics loop: `work` ns from the moment it starts, then video_sleep */
static void loop(uint64_t work)
{
	mono_now += work;
	const uint64_t t = genlock_next_deadline(tick, IV);
	slept = mono_now < t;
	if (slept) {
		mono_now = t;
		tick = t;
	} else {
		const uint64_t diff = mono_now - tick;
		const int count = (int)((diff > IV ? diff : IV) / IV);
		skipped += count - 1;
		tick += IV * (uint64_t)count;
	}
}

/* the distance of the running tick from the nearest grid point, ns */
static uint64_t off_grid(void)
{
	const uint64_t wall = tick + (uint64_t)wall_off;
	const uint64_t a = wall - genlock_grid_floor_ns(wall, IV);
	const uint64_t b = genlock_grid_next_boundary_ns(wall, IV) - wall;
	return a < b ? a : b;
}

static uint64_t slot(void)
{
	const uint64_t wall = tick + (uint64_t)wall_off;
	return (wall * 30 + 500000000ULL) / 1000000000ULL;
}

/* start on the grid, `phase` ns off */
static void start(uint64_t phase)
{
	wall_off = 1797692000000000000LL - 5000000000LL;
	mono_now = 5000000000ULL + phase;
	tick = mono_now;
	skipped = 0;
}

#define FAIL(code, ...) do { printf(__VA_ARGS__); printf("\n"); return code; } while (0)

int main(void)
{
	/* 1. on time: every tick sits on the grid, over second boundaries */
	start(0);
	uint64_t s0 = slot();
	for (int i = 1; i <= 300; i++) {
		loop(21 * MS);
		if (!slept || off_grid() > 100 || slot() != s0 + (uint64_t)i)
			FAIL(10, "on time: tick %d is %llu ns off", i, (unsigned long long)off_grid());
	}

	/* 2. strih-snv 15:57:10.480, wall minus sleep of each loop, ms x 100: one tick 20.9 ms late on a
	 * box with little reserve. No slot is crossed, and every sleep ends on the grid. */
	static const unsigned late[] = {5426, 2133, 2263, 2865, 3381, 3131, 2422, 2963, 3849, 2284, 2132, 3086,
					2655, 2356, 2309, 2298, 2051, 2221, 2108, 2105};
	start(0);
	s0 = slot();
	for (unsigned i = 0; i < sizeof late / sizeof late[0]; i++) {
		const uint64_t began = mono_now;
		loop(late[i] * 10000ULL);
		if (slept && mono_now - began > IV + 100000)
			FAIL(20, "late: loop %u slept on to %.2f ms", i, (double)(mono_now - began) / 1e6);
		if (slept && off_grid() > 100)
			FAIL(21, "late: loop %u woke %.2f ms off the grid", i, (double)off_grid() / 1e6);
		if (slot() != s0 + i + 1)
			FAIL(22, "late: loop %u crossed a slot", i);
	}
	if (skipped != 0 || !slept)
		FAIL(23, "late: skipped=%d, caught up=%d", skipped, (int)slept);

	/* 3. strih-snv 15:57:12.474: 8 ms after a grid point, the work ends past the next one. The tick goes
	 * back to the point it is nearest to, never on across the slot. */
	static const unsigned walk[] = {3242, 3180, 3368, 2762, 2887, 2492, 2634, 3062, 2600, 2284, 2001, 2210, 2362};
	start(8 * MS);
	uint64_t off = off_grid();
	for (unsigned i = 0; i < sizeof walk / sizeof walk[0]; i++) {
		const uint64_t began = tick;
		loop(walk[i] * 10000ULL);
		if (tick - began > IV + 100)
			FAIL(30, "walk: tick %u took %.2f ms", i, (double)(tick - began) / 1e6);
		if (off_grid() > off + 100)
			FAIL(31, "walk: tick %u moved away from the grid", i);
		off = off_grid();
	}
	if (off > 100)
		FAIL(32, "walk: still %.2f ms off the grid", (double)off / 1e6);

	/* 4. a wall step (issue 1372) still lands on the new grid in one tick */
	static const int64_t steps[] = {-51, 50, 13, -13, 20, -20, 7};
	for (unsigned i = 0; i < sizeof steps / sizeof steps[0]; i++) {
		start(0);
		for (int k = 0; k < 5; k++)
			loop(10 * MS);
		wall_off += steps[i] * (int64_t)MS;
		loop(10 * MS);
		if (!slept || off_grid() > 100)
			FAIL(40, "step %lld ms: %.2f ms off after one tick", (long long)steps[i], (double)off_grid() / 1e6);
		for (int k = 0; k < 30; k++) {
			loop(21 * MS);
			if (!slept || off_grid() > 100)
				FAIL(41, "step %lld ms: left the grid again", (long long)steps[i]);
		}
		/* 5. and a late tick right after a step does not cross a slot either */
		wall_off += steps[i] * (int64_t)MS;
		loop(10 * MS);
		s0 = slot();
		for (unsigned k = 0; k < sizeof late / sizeof late[0]; k++)
			loop(late[k] * 10000ULL);
		if (off_grid() > 100 || slot() != s0 + sizeof late / sizeof late[0])
			FAIL(50, "step %lld ms, then late: a slot was crossed", (long long)steps[i]);
	}
	/* 6. a step during a tick whose work runs past the nearest new grid point: the pending re-grid takes
	 * the next point after now, so it is still one tick */
	start(0);
	for (int k = 0; k < 5; k++)
		loop(10 * MS);
	wall_off += 13 * (int64_t)MS;
	loop(32 * MS);
	if (!slept || off_grid() > 100)
		FAIL(60, "step in a long tick: %.2f ms off after one tick", (double)off_grid() / 1e6);
	return 0;
}
"#;

#[test]
fn a_late_tick_catches_up_on_the_grid_and_crosses_no_slot() {
    let src = read("vendor/obs-studio/libobs/obs-video.c");
    let deadline = function(&src, "static uint64_t genlock_next_deadline(");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("render_tick_late_163_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.c");
    let bin = dir.join("harness.bin");
    fs::write(&harness, HARNESS.replace("LIFTED_DEADLINE", deadline)).expect("write the harness");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = std::process::Command::new(&cc)
        .args(["-std=gnu11", "-Wall", "-Wextra", "-Werror", "-O1"])
        .arg("-I")
        .arg(root().join("vendor/obs-studio/libobs"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#163: could not run the C compiler `{cc}` ({e})"));
    assert!(
        out.status.success(),
        "obs#163: the lifted genlock_next_deadline does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#163: the harness did not run");
    assert!(
        run.status.success(),
        "obs#163: harness exit {:?}:\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout)
    );
}

const NICE_HARNESS: &str = r#"
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>

#define LOG_WARNING 200
#define LOG_INFO 300
static int warnings, infos;
#define blog(level, ...) ((void)((level) == LOG_WARNING ? warnings++ : infos++), printf(__VA_ARGS__), printf("\n"))

/* the test may not go below nice 0: record the call, and the policy the thread had at it */
static int asked = 100, policy_at_call, refuse_nice, refuse_policy, calls;
static int test_setpriority(int which, id_t who, int n)
{
	(void)which;
	(void)who;
	calls++;
	asked = n;
	policy_at_call = sched_getscheduler(0);
	if (refuse_nice) {
		errno = EACCES;
		return -1;
	}
	return 0;
}
static int test_setscheduler(pid_t pid, int policy, const struct sched_param *p)
{
	if (refuse_policy) {
		errno = EPERM;
		return -1;
	}
	return sched_setscheduler(pid, policy, p);
}
#define setpriority(which, who, n) test_setpriority(which, who, n)
#define sched_setscheduler(pid, policy, p) test_setscheduler(pid, policy, p)

LIFTED_NICE

static int child_policy = -1;
static void *child(void *unused)
{
	child_policy = sched_getscheduler(0);
	return unused;
}

static void *graphics(void *unused)
{
	graphics_thread_raise();
	pthread_t t;
	pthread_create(&t, NULL, child, NULL);
	pthread_join(t, NULL);
	return unused;
}

int main(void)
{
	pthread_t t;
	pthread_create(&t, NULL, graphics, NULL);
	pthread_join(t, NULL);
	if (asked != -5 || calls != 1 || infos != 1 || warnings != 0) return 10;
	/* reset-on-fork first: no thread created in between inherits the nice */
	if (policy_at_call != (SCHED_OTHER | SCHED_RESET_ON_FORK)) return 11;
	if (child_policy != SCHED_OTHER) return 12;
	if (sched_getscheduler(0) != SCHED_OTHER) return 13; /* only that thread */

	refuse_nice = 1;
	graphics_thread_raise();
	if (calls != 2 || infos != 1 || warnings != 1) return 20;
	/* without reset-on-fork every thread it creates would run at -5: leave the nice alone */
	refuse_policy = 1;
	graphics_thread_raise();
	if (calls != 2 || infos != 1 || warnings != 2) return 21;
	return 0;
}
"#;

#[test]
fn the_graphics_thread_runs_at_nice_minus_5_and_its_children_do_not() {
    let src = read("vendor/obs-studio/libobs/obs-video.c");
    let thread = function(&src, "void *obs_graphics_thread(");
    let name = thread
        .find("os_set_thread_name(\"libobs: graphics thread\");")
        .expect("obs#163: the graphics thread has no name");
    let raise = thread
        .find("graphics_thread_raise();")
        .expect("obs#163: the graphics thread does not raise its nice");
    let first_loop = thread
        .find("while (obs_graphics_thread_loop(")
        .expect("obs#163: no graphics loop");
    assert!(name < raise && raise < first_loop);

    let lifted = function(&src, "static void graphics_thread_raise(void)");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("graphics_nice_163_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.c");
    let bin = dir.join("harness.bin");
    fs::write(&harness, NICE_HARNESS.replace("LIFTED_NICE", lifted)).expect("write the harness");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = std::process::Command::new(&cc)
        .args(["-std=gnu11", "-Wall", "-Wextra", "-Werror", "-pthread"])
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#163: could not run the C compiler `{cc}` ({e})"));
    assert!(
        out.status.success(),
        "obs#163: the lifted graphics_thread_raise does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#163: the harness did not run");
    assert!(
        run.status.success(),
        "obs#163: harness exit {:?}:\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout)
    );
}
