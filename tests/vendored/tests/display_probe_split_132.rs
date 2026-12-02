//! obs#132 (camera-box, strih-snv v0.4.74 E2E run 46799934329): one graphics loop took 112 ms,
//! `displays=100.82ms`, with thread cpu 23.66 ms and off_cpu 88.35 ms. The graphics thread was
//! blocked inside `render_displays()` (X / EGL), and the stall-probe line could not say which
//! display or which call. camera-box's ask: name the display and the call.
//!
//! The graphics `stall-probe:` line gains, after `past_deadline=`, the slowest display of the
//! iteration and its call split:
//! ` display=<id|mv<id>|none> make_current=..ms resize=..ms draw=..ms swap=..ms ctx=..ms`
//! - make_current = `gs_load_swapchain` (eglMakeCurrent on the window surface);
//! - resize = `gs_resize` on a size change (else ~0);
//! - draw = begin_scene + clear + the draw callbacks + end_scene;
//! - swap = `gs_present` (eglSwapInterval + eglSwapBuffers);
//! - ctx = the shared `gs_enter_context` / `gs_leave_context` around all displays.
//!
//! The pure pieces (`struct obs_display_probe`, `obs_display_probe_note`) live in
//! `obs-display-budget.h`; the line format in `obs-stall-probe-core.h`. Both are compiled as is.
//! The graphics thread only reads clocks and writes plain fields (the obs#110 hot-thread rule).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#132: read {rel}: {e}"))
}

/// Whitespace-normalised text, so the order checks survive clang-format.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn body_of(src: &str, signature: &str) -> String {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#132: `{signature}` not found"));
    let open = start + src[start..].find('{').unwrap();
    let mut depth = 0;
    for (i, ch) in src[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return src[start..open + i + 1].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("obs#132: unbalanced body for `{signature}`");
}

const HARNESS_C: &str = r#"
#include "obs-display-budget.h"
#include "obs-stall-probe-core.h"
#include <stdio.h>

#define MS 1000000ULL

int main(void)
{
    /* the MV flag is one value in both headers */
    if (OBS_DISPLAY_PROBE_MV != SP_GR_DISPLAY_MV) {
        fprintf(stderr, "FAIL: OBS_DISPLAY_PROBE_MV != SP_GR_DISPLAY_MV\n");
        return 1;
    }

    /* the slowest display of the iteration is kept, with its own split */
    struct obs_display_probe p = {0};
    p.ctx_ns = 7 * MS;
    obs_display_probe_note(&p, 1, 100 * MS, 101 * MS, 101 * MS, 103 * MS, 104 * MS); /* 4 ms */
    obs_display_probe_note(&p, OBS_DISPLAY_PROBE_MV | 2, 104 * MS, 105 * MS, 105 * MS, 110 * MS,
                           198 * MS); /* 94 ms, swap 88 */
    obs_display_probe_note(&p, 3, 198 * MS, 199 * MS, 199 * MS, 200 * MS, 201 * MS); /* 3 ms */
    if (p.id != (OBS_DISPLAY_PROBE_MV | 2) || p.make_current_ns != 1 * MS || p.resize_ns != 0 ||
        p.draw_ns != 5 * MS || p.swap_ns != 88 * MS || p.ctx_ns != 7 * MS) {
        fprintf(stderr, "FAIL: kept id=%llx mc=%llu rs=%llu dr=%llu sw=%llu ctx=%llu\n",
                (unsigned long long)p.id, (unsigned long long)p.make_current_ns,
                (unsigned long long)p.resize_ns, (unsigned long long)p.draw_ns,
                (unsigned long long)p.swap_ns, (unsigned long long)p.ctx_ns);
        return 2;
    }
    /* a display whose present was not ready (no draw, no swap) still counts its make_current */
    struct obs_display_probe q = {0};
    obs_display_probe_note(&q, 4, 10 * MS, 60 * MS, 61 * MS, 61 * MS, 61 * MS);
    if (q.id != 4 || q.make_current_ns != 50 * MS || q.resize_ns != 1 * MS || q.draw_ns != 0 ||
        q.swap_ns != 0) {
        fprintf(stderr, "FAIL: a not-ready display lost its make_current split\n");
        return 3;
    }
    /* a clock that went backwards never wraps to a huge value */
    struct obs_display_probe r = {0};
    obs_display_probe_note(&r, 5, 10 * MS, 9 * MS, 9 * MS, 9 * MS, 9 * MS);
    if (r.make_current_ns != 0 || r.swap_ns != 0) {
        fprintf(stderr, "FAIL: a backwards clock wrapped\n");
        return 4;
    }

    char line[1024];
    struct sp_record g = {0};
    g.kind = SP_KIND_GRAPHICS;
    g.start_ns = 1000000000ULL;
    g.end_ns = 1112000000ULL;
    g.phase_ns[SP_GR_DISPLAYS] = 100820000ULL;
    g.phase_ns[SP_GR_DISP_MAKE_CURRENT] = p.make_current_ns;
    g.phase_ns[SP_GR_DISP_RESIZE] = p.resize_ns;
    g.phase_ns[SP_GR_DISP_DRAW] = p.draw_ns;
    g.phase_ns[SP_GR_DISP_SWAP] = p.swap_ns;
    g.phase_ns[SP_GR_DISP_CTX] = p.ctx_ns;
    g.value[0] = 2;
    g.value[1] = p.id;
    sp_format(line, sizeof(line), &g, "05:26:53.500", NULL, NULL, NULL);
    printf("MV %s\n", line);
    g.value[1] = 1;
    sp_format(line, sizeof(line), &g, "05:26:53.500", NULL, NULL, NULL);
    printf("PLAIN %s\n", line);
    g.value[1] = 0;
    sp_format(line, sizeof(line), &g, "05:26:53.500", NULL, NULL, NULL);
    printf("NONE %s\n", line);
    return 0;
}
"#;

fn harness_lines() -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("obs132-probe-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("h.c");
    fs::write(&src, HARNESS_C).unwrap();
    let bin = dir.join("h");
    let out = Command::new("cc")
        .args([
            "-std=gnu17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Wno-format-nonliteral",
            "-Werror",
            "-I",
        ])
        .arg(root().join("vendor/obs-studio/libobs"))
        .arg(&src)
        .arg("-pthread")
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#132: a C compiler (cc) is required -- this gate never skips");
    assert!(
        out.status.success(),
        "obs#132: the harness does not compile:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#132: run the harness");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "obs#132: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn the_graphics_line_names_the_slowest_display_and_its_call_132() {
    let lines = harness_lines();
    let get = |p: &str| {
        lines
            .iter()
            .find(|l| l.starts_with(&format!("{p} ")))
            .unwrap_or_else(|| panic!("obs#132: no {p} line in {lines:?}"))
            .clone()
    };
    let head = "stall-probe: graphics loop at 05:26:53.500 wall=112.00ms lagged=2 begin=0.00ms \
                tick=0.00ms output=0.00ms drm=0.00ms displays=100.82ms tasks=0.00ms sleep=0.00ms \
                past_deadline=0.00ms";
    let split = "make_current=1.00ms resize=0.00ms draw=5.00ms swap=88.00ms ctx=7.00ms";
    assert_eq!(
        get("MV"),
        format!("MV {head} display=mv2 {split} | box n/a")
    );
    assert_eq!(
        get("PLAIN"),
        format!("PLAIN {head} display=1 {split} | box n/a")
    );
    assert_eq!(
        get("NONE"),
        format!("NONE {head} display=none {split} | box n/a")
    );
}

/// render_displays() resets the probe and times the shared context; render_display() stamps its
/// calls in order and notes them after the present; the graphics loop copies them into the record.
#[test]
fn the_display_stage_is_stamped_and_handed_to_the_probe_132() {
    let internal = read("vendor/obs-studio/libobs/obs-internal.h");
    assert!(
        internal.contains("#include \"obs-display-budget.h\""),
        "obs#132: obs-internal.h includes obs-display-budget.h for struct obs_display_probe"
    );
    assert!(
        squash(&internal).contains("struct obs_display_probe display_probe;"),
        "obs#132: obs_core_video carries the per-iteration display probe"
    );

    let video = read("vendor/obs-studio/libobs/obs-video.c");
    let rd = squash(&body_of(&video, "static inline void render_displays(void)"));
    let reset = rd
        .find("obs->video.display_probe = (struct obs_display_probe){0};")
        .expect("obs#132: render_displays resets the probe");
    let enter = rd.find("gs_enter_context(obs->video.graphics);").unwrap();
    let leave = rd.find("gs_leave_context();").unwrap();
    assert!(
        rd.contains("obs->video.display_probe.ctx_ns ="),
        "obs#132: render_displays times the context enter/leave"
    );
    assert!(reset < enter && enter < leave);
    // review: the reset runs before the `data.valid` early return, so an iteration that renders
    // no display never reports the previous iteration's display
    let valid = rd.find("if (!obs->data.valid)").unwrap();
    assert!(
        reset < valid,
        "obs#132: render_displays resets the probe before its data.valid early return"
    );
    let t0 = rd.find("const uint64_t ctx_t0 = os_gettime_ns();").unwrap();
    let t1 = rd.find("const uint64_t ctx_t1 = os_gettime_ns();").unwrap();
    let t2 = rd.find("const uint64_t ctx_t2 = os_gettime_ns();").unwrap();
    let ctx = rd
        .find("obs->video.display_probe.ctx_ns = (ctx_t1 - ctx_t0) + (os_gettime_ns() - ctx_t2);")
        .expect("obs#132: ctx = the enter span + the leave span");
    assert!(t0 < enter && enter < t1 && t1 < t2 && t2 < leave && leave < ctx);

    let lp = squash(&body_of(
        &video,
        "bool obs_graphics_thread_loop(struct obs_graphics_context *context)",
    ));
    for needle in [
        "rec.phase_ns[SP_GR_DISP_MAKE_CURRENT] = obs->video.display_probe.make_current_ns;",
        "rec.phase_ns[SP_GR_DISP_RESIZE] = obs->video.display_probe.resize_ns;",
        "rec.phase_ns[SP_GR_DISP_DRAW] = obs->video.display_probe.draw_ns;",
        "rec.phase_ns[SP_GR_DISP_SWAP] = obs->video.display_probe.swap_ns;",
        "rec.phase_ns[SP_GR_DISP_CTX] = obs->video.display_probe.ctx_ns;",
        "rec.value[1] = obs->video.display_probe.id;",
    ] {
        assert!(
            lp.contains(needle),
            "obs#132: the graphics record lacks `{needle}`"
        );
    }
    assert!(
        lp.find("rec.value[1] = obs->video.display_probe.id;")
            .unwrap()
            < lp.find("obs_stall_probe_submit(&rec, &sp_span, sp_mark[6]);")
                .unwrap()
    );

    let disp = read("vendor/obs-studio/libobs/obs-display.c");
    let begin = squash(&body_of(&disp, "static inline bool render_display_begin("));
    let load = begin.find("gs_load_swapchain(display->swap);").unwrap();
    let loaded = begin
        .find("*loaded_ns = os_gettime_ns();")
        .expect("obs#132: render_display_begin stamps after gs_load_swapchain");
    let resized = begin
        .find("*resized_ns = os_gettime_ns();")
        .expect("obs#132: render_display_begin stamps after the resize");
    let ready = begin.find("gs_is_present_ready()").unwrap();
    assert!(load < loaded && loaded < resized && resized < ready);

    let rd = squash(&body_of(
        &disp,
        "void render_display(struct obs_display *display)",
    ));
    let present = rd.find("gs_present();").unwrap();
    let drawn = rd
        .find("drawn_ns = os_gettime_ns();")
        .expect("obs#132: render_display stamps the end of the draw");
    let note = rd
        .find("obs_display_probe_note(&obs->video.display_probe,")
        .expect("obs#132: render_display notes its split");
    assert!(drawn < present && present < note);
    // the exact hand-off: each stamp feeds its own slot
    for needle in [
        "uint64_t loaded_ns = render_begin_ns, resized_ns = render_begin_ns, drawn_ns = 0;",
        "if (render_display_begin(display, cx, cy, update_color_space, &loaded_ns, &resized_ns)) {",
        "const uint64_t end_ns = drawn_ns ? os_gettime_ns() : resized_ns;",
        "obs_display_probe_note(&obs->video.display_probe, probe_id, render_begin_ns, loaded_ns, resized_ns, drawn_ns ? drawn_ns : resized_ns, end_ns);",
    ] {
        assert!(rd.contains(needle), "obs#132: render_display lacks `{needle}`");
    }
    assert!(
        rd.contains("const uint64_t probe_id = display->render_divisor > 1 ? (OBS_DISPLAY_PROBE_MV | display->render_audit_id) : display->gate_audit_id;"),
        "obs#132: the MV is named by its monitor id, every other display by its display-audit id"
    );
}
