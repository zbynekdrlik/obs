//! obs#130 (camera-box#1569, E2E 46748270415 on strih-snv, v0.4.72): the program still lagged
//! (one repeated + one skipped frame) under the full E2E load. The obs#125 Multiview gate works
//! (MV 15 fps), but `render_display()` gated only `render_divisor > 1`. The main window's Studio
//! Mode preview + program displays rendered and swapped on every tick: displays=20-34 ms on top of
//! output=6-19 ms, so the graphics loop ran 36-51 ms on a 33 ms tick.
//!
//! Owner rule (ROZHODNUTE 1.12 14:11): only the program path into the stream is lossless; every
//! display is a branch that lowers its rate.
//!
//! The fix:
//! - every display goes through the obs#125 gate (cost max(EWMA, peak), 70 % budget, the fps
//!   floor); a display with divisor <= 1 uses effective divisor 1;
//! - at most ONE over-budget (floor-forced) render per tick across all displays, so the floors of
//!   several displays cannot fire on the same tick, and a floor render that would run the whole
//!   tick past its interval waits too. A deferred display waits up to
//!   `obs_display_hard_max_skips(max_skips)` = 2 * max_skips + 1 skips in a row; at the hard cap
//!   it renders regardless (the fps guarantee beats the token).
//!   `obs_display_floor_defer()` in `obs-display-budget.h` decides it.
//!
//! RED: the header has neither function, so the harness does not compile.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

const HARNESS_C: &str = r#"
#include "obs-display-budget.h"
#include <stdio.h>
#include <stdint.h>
#include <stdbool.h>

#define MS 1000000ULL
#define N 3 /* the list order of render_displays(): the MV projector (newest), preview, program */

struct disp {
    uint32_t divisor; /* 2 = the MV projector, 0 = a main-window display */
    uint64_t base, spike;
    int spike_every;
    uint64_t ewma, peak;
    uint32_t consec, counter;
    int renders, max_consec, deferred;
};

/* Replays render_display() for every display on one tick. gated = false is the old v0.4.72
 * path: only the MV is gated, the others render every tick. Returns the tick's graphics time. */
static uint64_t tick(struct disp *d, uint64_t pre, uint64_t interval, bool gated, int *over_budget_renders,
                     int *capped_renders)
{
    const uint64_t budget = obs_display_mv_budget_ns(interval);
    const uint32_t k = obs_display_max_consecutive_skips(interval);
    uint64_t elapsed = pre;
    bool forced_taken = false;
    *over_budget_renders = 0;
    *capped_renders = 0;
    for (int i = 0; i < N; i++) {
        struct disp *x = &d[i];
        const bool mv = x->divisor > 1;
        if (mv || gated) {
            uint32_t eff = mv ? obs_effective_render_divisor(x->divisor, interval) : 1u;
            x->counter++;
            const uint64_t cost = obs_display_mv_cost_ns(x->ewma, x->peak);
            bool skip = obs_display_should_skip_k(eff, x->counter, cost, elapsed, budget, x->consec, k);
            if (!skip && gated && obs_display_floor_defer(cost, elapsed, budget, interval, x->consec, k, forced_taken)) {
                skip = true;
                x->deferred++;
            }
            if (skip) {
                x->consec++;
                if ((int)x->consec > x->max_consec)
                    x->max_consec = (int)x->consec;
                continue;
            }
            if (cost != 0 && elapsed + cost > budget) {
                forced_taken = true;
                if (gated && x->consec >= obs_display_hard_max_skips(k))
                    (*capped_renders)++; /* the hard cap beats the token */
                else
                    (*over_budget_renders)++;
            }
        }
        const uint64_t dur = (x->spike_every > 0 && (x->renders + 1) % x->spike_every == 0) ? x->spike : x->base;
        elapsed += dur;
        x->renders++;
        x->ewma = x->ewma ? (x->ewma * 3 + dur) / 4 : dur;
        x->peak = obs_display_mv_peak_update(x->peak, dur);
        x->consec = 0;
    }
    return elapsed;
}

static int run(bool gated, bool stress, int *late, int *max_over, int *capped, struct disp *d)
{
    const uint64_t i30 = 33333333ULL;
    const int ticks = 30 * 60;
    struct disp init[N] = {
        {2, 15 * MS, 21 * MS, 7, 0, 0, 0, 0, 0, 0, 0}, /* MV: mv_ewma 10-21 ms */
        {0, 9 * MS, 12 * MS, 9, 0, 0, 0, 0, 0, 0, 0},  /* Studio Mode preview */
        {0, 9 * MS, 12 * MS, 11, 0, 0, 0, 0, 0, 0, 0}, /* Studio Mode program display */
    };
    for (int i = 0; i < N; i++)
        d[i] = init[i];
    *late = 0;
    *max_over = 0;
    *capped = 0;
    for (int t = 0; t < ticks; t++) {
        /* output=6-19 ms: 8 ms, with a 19 ms tick (recording + QR burns) every 5th; stress=true
         * adds 3 ticks in a row where output alone (40 ms) passes the interval, every 30 ticks */
        uint64_t pre = (t % 5 == 4) ? 19 * MS : 8 * MS;
        if (stress && t % 30 >= 27)
            pre = 40 * MS;
        int over = 0, cap = 0;
        if (tick(d, pre, i30, gated, &over, &cap) > i30)
            (*late)++;
        if (over > *max_over)
            *max_over = over;
        *capped += cap;
    }
    return ticks;
}

int main(void)
{
    const uint64_t i30 = 33333333ULL, i60 = 16666667ULL;
    if (obs_display_hard_max_skips(obs_display_max_consecutive_skips(i30)) != 3 ||
        obs_display_hard_max_skips(obs_display_max_consecutive_skips(i60)) != 7) {
        fprintf(stderr, "FAIL: the hard cap is not 2 * max_skips + 1 (30 fps: 3, 60 fps: 7)\n");
        return 1;
    }
    /* the defer decision: an over-budget render waits when the tick's token is taken or when it
     * would run past the interval, below the hard cap */
    const uint64_t I = 33 * MS;
    if (obs_display_floor_defer(10 * MS, 5 * MS, 23 * MS, I, 1, 1, true) ||  /* fits the budget */
        obs_display_floor_defer(0, 30 * MS, 23 * MS, I, 1, 1, true) ||       /* warm-up render */
        obs_display_floor_defer(10 * MS, 20 * MS, 23 * MS, I, 1, 1, false) || /* takes the token */
        !obs_display_floor_defer(10 * MS, 20 * MS, 23 * MS, I, 1, 1, true) ||
        !obs_display_floor_defer(10 * MS, 20 * MS, 23 * MS, I, 2, 1, true) ||
        !obs_display_floor_defer(10 * MS, 25 * MS, 23 * MS, I, 1, 1, false) || /* past the interval */
        obs_display_floor_defer(10 * MS, 25 * MS, 23 * MS, I, 3, 1, false) ||
        obs_display_floor_defer(10 * MS, 20 * MS, 23 * MS, I, 3, 1, true)) { /* the hard cap */
        fprintf(stderr, "FAIL: obs_display_floor_defer decides wrong\n");
        return 2;
    }

    struct disp d[N];
    int late_old, over_old, cap_old, late_new, over_new, cap_new;
    const int ticks = run(false, false, &late_old, &over_old, &cap_old, d);
    run(true, false, &late_new, &over_new, &cap_new, d);
    printf("old late=%d new late=%d over=%d capped=%d renders mv=%d preview=%d program=%d max_consec=%d/%d/%d\n",
           late_old, late_new, over_new, cap_new, d[0].renders, d[1].renders, d[2].renders, d[0].max_consec,
           d[1].max_consec, d[2].max_consec);
    if (over_new > 1) {
        fprintf(stderr, "FAIL: a tick carried %d over-budget display renders (the floors fired together)\n",
                over_new);
        return 3;
    }
    /* each display still renders at >= canvas / (hard cap + 1) = 7.5 fps, never a few fps */
    for (int i = 0; i < N; i++) {
        if (d[i].max_consec > 3 || d[i].renders < ticks / 4) {
            fprintf(stderr, "FAIL: display %d rendered %d of %d ticks (longest skip run %d)\n", i,
                    d[i].renders, ticks, d[i].max_consec);
            return 4;
        }
    }
    /* the main-window displays now lower their rate under load */
    if (d[1].renders >= ticks || d[2].renders >= ticks) {
        fprintf(stderr, "FAIL: a main-window display still renders every tick\n");
        return 5;
    }
    /* v0.4.72 runs late on most ticks under this load; the gate cuts that at least 4x */
    if (late_old < ticks / 2 || late_new * 4 > late_old) {
        fprintf(stderr, "FAIL: late program ticks old %d, new %d of %d\n", late_old, late_new, ticks);
        return 6;
    }
    /* the owner's "a few fps is not": even when output alone passes the interval for 3 ticks in a
     * row, every display keeps the hard-cap rate (no skip run longer than 3 at 30 fps) */
    int late_s, over_s, cap_s;
    run(true, true, &late_s, &over_s, &cap_s, d);
    for (int i = 0; i < N; i++) {
        if (d[i].max_consec > 3 || d[i].renders < ticks / 4) {
            fprintf(stderr, "FAIL: stress: display %d rendered %d of %d ticks (longest skip run %d)\n", i,
                    d[i].renders, ticks, d[i].max_consec);
            return 7;
        }
    }
    if (over_s > 1) {
        fprintf(stderr, "FAIL: stress: a tick carried %d over-budget renders below the hard cap\n", over_s);
        return 8;
    }
    printf("ok\n");
    return 0;
}
"#;

#[test]
fn every_display_lowers_its_rate_and_one_floor_render_per_tick() {
    let dir = std::env::temp_dir().join(format!("obs130-gate-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("h.c");
    fs::write(&src, HARNESS_C).unwrap();
    let bin = dir.join("h");
    let out = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(root().join("vendor/obs-studio/libobs"))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#130: run cc");
    assert!(
        out.status.success(),
        "obs#130: the harness does not compile against obs-display-budget.h:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#130: run the harness");
    assert!(
        run.status.success(),
        "obs#130: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

/// render_display() gates and measures every display, not only `render_divisor > 1`.
#[test]
fn render_display_gates_every_display() {
    let src = fs::read_to_string(root().join("vendor/obs-studio/libobs/obs-display.c")).unwrap();
    let body = &src[src
        .find("void render_display(struct obs_display *display)")
        .expect("obs#130: no render_display()")..];
    let body = &body[..body.find("\n}\n").unwrap()];
    for needle in [
        "obs_display_floor_defer(cost, elapsed, budget, interval, display->render_consecutive_skips, max_skips,",
        "obs->video.display_forced_tick_ns = tick_start;",
        "const uint64_t render_begin_ns = os_gettime_ns();",
        "\"display-audit: id=%u",
    ] {
        assert!(
            body.contains(needle),
            "obs#130: render_display() has no `{needle}`"
        );
    }
    // the order: the display-audit branch closes, then the gate (outside the MV branch) runs for
    // every non-vsync display, the defer check comes after the skip check, and the token is
    // taken only after the defer check let the render through
    let pos = |n: &str| {
        body.find(n)
            .unwrap_or_else(|| panic!("obs#130: render_display() has no `{n}`"))
    };
    let audit = pos("\"display-audit: id=%u");
    let gate = pos("if (!display->vsync && ewma != 0 && interval != 0 && tick_start != 0) {");
    let skip = pos("if (obs_display_should_skip_k(effective_divisor,");
    let defer = pos("if (obs_display_floor_defer(");
    let take = pos("obs->video.display_forced_tick_ns = tick_start;");
    let draw = pos("render_display_begin(display, cx, cy, update_color_space)");
    assert!(
        audit < gate && gate < skip && skip < defer && defer < take && take < draw,
        "obs#130: render_display() runs the gate pieces out of order"
    );
    // the gate itself no longer sits inside the MV-only branch
    assert!(
        !body.contains("if (display->render_divisor > 1) {\n\t\tdisplay->render_frame_counter++;\n\t\tconst uint64_t interval"),
        "obs#130: the budget gate still runs only for the Multiview"
    );
    let internal =
        fs::read_to_string(root().join("vendor/obs-studio/libobs/obs-internal.h")).unwrap();
    assert!(
        internal.contains("uint64_t display_forced_tick_ns;"),
        "obs#130: obs-internal.h has no per-tick forced-render token"
    );
}
