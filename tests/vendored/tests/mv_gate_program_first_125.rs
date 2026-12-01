//! obs#125 (camera-box#1569, strih-snv 1.12.2026): the Multiview projector must never delay the
//! program tick. Owner rule (ROZHODNUTE 1.12 14:11): a low-priority branch lowers its fps
//! instead. ~15 fps is fine, a few fps is not.
//!
//! On strih's 30 fps canvas the effective divisor is 1, so only the budget gate throttles the MV.
//! The gate rendered whenever `elapsed + ewma <= 90 % of the interval`: pre_mv ~7 ms + an MV EWMA
//! of ~22 ms = 29 ms <= 30 ms, so the MV rendered on every tick. Its spikes (~35 ms) then pushed
//! the program tick 5-6 ms past its deadline, and all 5 JXS inputs dropped a frame (genlock
//! dropped_due) every ~3-4 min. The EWMA (alpha 1/4) hides the spikes, and the tick-count floor
//! (K=3) means 7.5 fps on a 30 fps canvas.
//!
//! The fix, in the pure header `vendor/obs-studio/libobs/obs-display-budget.h`:
//! - `obs_display_mv_cost_ns(ewma, peak)`: the gate tests max(EWMA, a decaying recent peak);
//! - `obs_display_mv_peak_update(peak, dur)`: the peak after a render;
//! - `obs_display_mv_budget_ns(interval)`: 70 % of the interval for the MV;
//! - `obs_display_max_consecutive_skips(interval)`: an fps-based floor, >= 15 fps;
//! - `obs_display_should_skip_k(..., max_skips)`: the gate with that floor.
//!
//! `render_display()` (obs-display.c) uses all of them. The harness below replays its loop on
//! strih's numbers and on a 60 fps canvas.
//!
//! RED: the header has none of these functions, so the harness does not compile (this repo's
//! pattern for a header + harness change, see obs_display_budget.rs).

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

struct sim {
    int renders, max_consec_skips, max_consec_renders, late_ticks;
};

/* Replays render_display()'s MV path: frame_counter++, the gate, and after a real render the EWMA
 * (alpha 1/4), the peak and the skip-run reset. The MV's render cost is `base`, with a `spike`
 * on every `spike_every`-th render. A tick is late when pre + the MV render passes the interval. */
static struct sim run(uint64_t interval, uint32_t divisor, uint64_t pre, uint64_t base, uint64_t spike,
                      int spike_every, int ticks)
{
    struct sim s = {0, 0, 0, 0};
    uint64_t ewma = 0, peak = 0;
    uint32_t consec = 0, counter = 0;
    int run_renders = 0;
    const uint32_t eff = obs_effective_render_divisor(divisor, interval);
    const uint64_t budget = obs_display_mv_budget_ns(interval);
    const uint32_t k = obs_display_max_consecutive_skips(interval);
    for (int i = 0; i < ticks; i++) {
        counter++;
        const uint64_t cost = obs_display_mv_cost_ns(ewma, peak);
        if (obs_display_should_skip_k(eff, counter, cost, pre, budget, consec, k)) {
            consec++;
            run_renders = 0;
            if ((int)consec > s.max_consec_skips)
                s.max_consec_skips = (int)consec;
            continue;
        }
        const uint64_t dur = (spike_every > 0 && (s.renders + 1) % spike_every == 0) ? spike : base;
        if (pre + dur > interval)
            s.late_ticks++;
        s.renders++;
        run_renders++;
        if (run_renders > s.max_consec_renders)
            s.max_consec_renders = run_renders;
        ewma = ewma ? (ewma * 3 + dur) / 4 : dur;
        peak = obs_display_mv_peak_update(peak, dur);
        consec = 0;
    }
    return s;
}

#define MS 1000000ULL

int main(void)
{
    const uint64_t i30 = 33333333ULL, i60 = 16666667ULL, i25 = 40000000ULL, i50 = 20000000ULL;
    const int ticks = 30 * 60; /* one minute at 30 fps */

    /* the fps-based floor: the MV renders at >= ~15 fps, never a few fps */
    if (obs_display_max_consecutive_skips(i30) != 1 || obs_display_max_consecutive_skips(i60) != 3 ||
        obs_display_max_consecutive_skips(i25) != 1 || obs_display_max_consecutive_skips(i50) != 2) {
        fprintf(stderr, "FAIL: the floor is 30fps:%u 60fps:%u 25fps:%u 50fps:%u skips, want 1/3/1/2\n",
                obs_display_max_consecutive_skips(i30), obs_display_max_consecutive_skips(i60),
                obs_display_max_consecutive_skips(i25), obs_display_max_consecutive_skips(i50));
        return 1;
    }
    if (obs_display_mv_budget_ns(i30) != i30 * 7 / 10) {
        fprintf(stderr, "FAIL: the MV budget is not 70 %% of the interval\n");
        return 2;
    }
    if (obs_display_mv_cost_ns(22 * MS, 35 * MS) != 35 * MS || obs_display_mv_cost_ns(22 * MS, 0) != 22 * MS) {
        fprintf(stderr, "FAIL: the MV cost is not max(ewma, peak)\n");
        return 3;
    }
    /* the peak takes a new max at once and decays slowly, never below the last render */
    if (obs_display_mv_peak_update(20 * MS, 35 * MS) != 35 * MS ||
        obs_display_mv_peak_update(35 * MS, 22 * MS) >= 35 * MS ||
        obs_display_mv_peak_update(35 * MS, 22 * MS) < 30 * MS ||
        obs_display_mv_peak_update(22 * MS, 22 * MS) < 22 * MS) {
        fprintf(stderr, "FAIL: the peak update is wrong\n");
        return 4;
    }

    /* strih (camera-box#1569): 30 fps canvas, divisor 2 (effective 1), pre 7 ms, MV 22 ms with a
     * 35 ms spike every 7th render. The MV must never render on two ticks in a row (every other
     * program tick is MV-free, so a spike's overrun is absorbed), and it must render at 15 fps. */
    struct sim s = run(i30, 2, 7 * MS, 22 * MS, 35 * MS, 7, ticks);
    if (s.max_consec_renders > 1) {
        fprintf(stderr, "FAIL: strih: the MV rendered %d ticks in a row (the program has no MV-free tick)\n",
                s.max_consec_renders);
        return 5;
    }
    if (s.renders < ticks / 2 - 1 || s.max_consec_skips > 1) {
        fprintf(stderr, "FAIL: strih: the MV rendered %d of %d ticks (longest skip run %d), below 15 fps\n",
                s.renders, ticks, s.max_consec_skips);
        return 6;
    }
    /* The accepted trade-off (owner: ~15 fps is fine): a forced render still costs what it costs.
     * Only a spike render (7 + 35 ms) runs its tick late, never a normal one (7 + 22 ms), and the
     * tick after it is MV-free (max_consec_renders above). */
    if (s.late_ticks != s.renders / 7) {
        fprintf(stderr, "FAIL: strih: %d late program ticks, want only the %d spike renders\n", s.late_ticks,
                s.renders / 7);
        return 10;
    }

    /* a light MV on the same canvas (pre 7 + 10 ms << 70 %) keeps its full 30 fps */
    s = run(i30, 2, 7 * MS, 10 * MS, 12 * MS, 7, ticks);
    if (s.renders != ticks) {
        fprintf(stderr, "FAIL: a light MV on a 30 fps canvas rendered %d of %d ticks\n", s.renders, ticks);
        return 7;
    }
    if (s.late_ticks != 0) {
        fprintf(stderr, "FAIL: a light MV on a 30 fps canvas made %d program ticks late\n", s.late_ticks);
        return 11;
    }

    /* 60 fps canvas (divisor 2): a heavy MV is still >= 15 fps, never more than 3 skips in a row */
    s = run(i60, 2, 4 * MS, 14 * MS, 20 * MS, 5, 60 * 60);
    if (s.max_consec_skips > 3 || s.renders < 60 * 60 / 4 - 1) {
        fprintf(stderr, "FAIL: 60 fps: the MV rendered %d of %d ticks (longest skip run %d)\n", s.renders,
                60 * 60, s.max_consec_skips);
        return 8;
    }
    /* and a light one keeps the divisor's 30 fps: every even tick, plus the warm-up render on tick 1
     * (cost 0 renders once to measure, before the cadence skip) */
    s = run(i60, 2, 3 * MS, 5 * MS, 6 * MS, 5, 60 * 60);
    if (s.renders != 60 * 60 / 2 + 1) {
        fprintf(stderr, "FAIL: 60 fps: a light MV rendered %d, want %d (the divisor's 30 fps)\n", s.renders,
                60 * 60 / 2 + 1);
        return 9;
    }
    printf("ok\n");
    return 0;
}
"#;

#[test]
fn the_multiview_never_takes_two_program_ticks_in_a_row_on_strih() {
    let dir = std::env::temp_dir().join(format!("obs125-mv-{}", std::process::id()));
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
        .expect("obs#125: run cc");
    assert!(
        out.status.success(),
        "obs#125: the harness does not compile against obs-display-budget.h:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#125: run the harness");
    assert!(
        run.status.success(),
        "obs#125: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

/// render_display() must use the new gate pieces, not the old 90 % / EWMA-only path.
#[test]
fn render_display_gates_the_multiview_on_cost_budget_and_floor() {
    let src = fs::read_to_string(root().join("vendor/obs-studio/libobs/obs-display.c")).unwrap();
    for needle in [
        "obs_display_mv_cost_ns(ewma, display->render_peak_ns)",
        "obs_display_mv_budget_ns(interval)",
        "obs_display_max_consecutive_skips(interval)",
        "obs_display_should_skip_k(",
        "display->render_peak_ns = obs_display_mv_peak_update(display->render_peak_ns, dur);",
    ] {
        assert!(
            src.contains(needle),
            "obs#125: render_display() does not call `{needle}`"
        );
    }
    assert!(
        !src.contains("interval - interval / 10; /* 90% safety margin */"),
        "obs#125: render_display() still budgets the MV at 90 % of the interval"
    );
}
