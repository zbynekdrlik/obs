//! obs#155 (camera-box#1616, shading#44): a scene's NDI output (`ndi_filter`: strih's Grading and
//! interkom) kept the Multiview's lowered rate. The filter made its frame only inside its own
//! `video_render`, which libobs calls only when something draws the scene. For these scenes that is
//! the Multiview cell, so since obs#125 the output followed the Multiview down to 15 fps, and to
//! nothing when no display drew the scene. Its #879 gate also counted the Multiview's time
//! (`max(elapsed, last_tick_total)`, the previous tick's total holding the Multiview).
//!
//! The fix is a pass of its own in the graphics tick: program (`output_frames`), then the aux
//! senders (`render_aux_senders`), then the displays. The sender renders its scene there itself,
//! gated on the time since the tick start only (`obs_aux_pass_should_skip`), and its `video_render`
//! only passes the picture through.
//!
//! RED: the header has no `obs_aux_pass_should_skip`, libobs has no aux pass, and the filter still
//! renders and sends from `video_render`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#155: read {rel}: {e}"))
}

/// The source with `//` and `/* */` comments blanked, so a mention in a comment proves nothing.
fn code(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c as char);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
        } else if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    out
}

/// The body of the function whose definition starts with `head` (up to its matching brace).
fn body<'a>(src: &'a str, head: &str) -> &'a str {
    let start = src
        .find(head)
        .unwrap_or_else(|| panic!("obs#155: no `{head}`"));
    let open = start + src[start..].find('{').expect("obs#155: no body");
    let mut depth = 0usize;
    for (k, ch) in src[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open..=open + k];
                }
            }
            _ => {}
        }
    }
    panic!("obs#155: `{head}` never closes")
}

const HARNESS_C: &str = r#"
#include "obs-display-budget.h"
#include <stdio.h>
#include <stdint.h>
#include <stdbool.h>

#define MS 1000000ULL

struct sender {
    uint32_t divisor;
    uint64_t cost, ewma;
    uint32_t consec, counter;
    int renders, max_gap, gap;
};

/* One aux pass: the senders in order, right after the program. Returns the time it ends at. */
static uint64_t pass(struct sender *s, int n, uint64_t program_ns, uint64_t interval)
{
    uint64_t elapsed = program_ns;
    for (int i = 0; i < n; i++) {
        struct sender *x = &s[i];
        x->counter++;
        if (obs_aux_pass_should_skip(x->divisor, x->counter, x->ewma, elapsed, interval, x->consec)) {
            x->consec++;
            x->gap++;
            if (x->gap > x->max_gap)
                x->max_gap = x->gap;
            continue;
        }
        elapsed += x->cost;
        x->ewma = x->ewma ? (x->ewma * 3 + x->cost) / 4 : x->cost;
        x->consec = 0;
        x->gap = 0;
        x->renders++;
    }
    return elapsed;
}

int main(void)
{
    const uint64_t i30 = 33333333ULL, i60 = 16666667ULL;
    const int ticks = 300;

    /* strih under load: the program is done 14 ms into the tick; Grading and interkom cost 5 ms
     * each. Both keep the canvas rate: nothing but the program runs before them. */
    struct sender a[2] = {{2, 5 * MS, 0, 0, 0, 0, 0, 0}, {2, 5 * MS, 0, 0, 0, 0, 0, 0}};
    for (int t = 0; t < ticks; t++)
        pass(a, 2, 14 * MS, i30);
    for (int i = 0; i < 2; i++) {
        if (a[i].renders != ticks) {
            fprintf(stderr, "FAIL: sender %d rendered %d of %d ticks after a 14 ms program\n", i, a[i].renders, ticks);
            return 1;
        }
    }

    /* A program that takes 28 ms of 33: a 5 ms sender does not fit the 90 % budget, so it yields,
     * but never more than OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS ticks in a row. */
    struct sender b[1] = {{2, 5 * MS, 0, 0, 0, 0, 0, 0}};
    for (int t = 0; t < ticks; t++)
        pass(b, 1, 28 * MS, i30);
    if (b[0].max_gap > (int)OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS) {
        fprintf(stderr, "FAIL: a sender skipped %d ticks in a row (cap %u)\n", b[0].max_gap,
                OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS);
        return 2;
    }
    if (b[0].renders < ticks / (int)(OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS + 1)) {
        fprintf(stderr, "FAIL: a sender rendered %d of %d ticks under a heavy program\n", b[0].renders, ticks);
        return 3;
    }
    if (b[0].renders == ticks) {
        fprintf(stderr, "FAIL: a sender that does not fit never yielded to the program\n");
        return 4;
    }

    /* A sender's own divisor still caps it: divisor 2 on a 60 fps canvas sends 30 fps. */
    struct sender c[1] = {{2, 2 * MS, 0, 0, 0, 0, 0, 0}};
    for (int t = 0; t < ticks; t++)
        pass(c, 1, 4 * MS, i60);
    if (c[0].renders < ticks / 2 - 1 || c[0].renders > ticks / 2 + 1) {
        fprintf(stderr, "FAIL: divisor 2 on 60 fps rendered %d of %d ticks\n", c[0].renders, ticks);
        return 5;
    }
    printf("ok\n");
    return 0;
}
"#;

/// The pure decision: elapsed since the tick start only, 90 % of the interval, the #293 cap.
#[test]
fn a_scene_sender_keeps_the_canvas_rate_after_the_program_and_yields_only_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("h.c");
    fs::write(&src, HARNESS_C).unwrap();
    let bin = dir.path().join("h");
    let out = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(root().join("vendor/obs-studio/libobs"))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#155: run cc");
    assert!(
        out.status.success(),
        "obs#155: the harness does not compile against obs-display-budget.h:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#155: run the harness");
    assert!(
        run.status.success(),
        "obs#155: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

/// The graphics tick runs the aux pass after the program and before the displays.
#[test]
fn the_graphics_tick_runs_the_aux_pass_between_program_and_displays() {
    let video = code(&read("vendor/obs-studio/libobs/obs-video.c"));
    let tick = body(
        &video,
        "bool obs_graphics_thread_loop(struct obs_graphics_context *context)",
    );
    let program = tick
        .find("output_frames();")
        .expect("obs#155: no output_frames() in the tick");
    let aux = tick
        .find("render_aux_senders();")
        .expect("obs#155: the tick has no aux pass (render_aux_senders)");
    let displays = tick
        .find("render_displays();")
        .expect("obs#155: no render_displays() in the tick");
    assert!(
        program < aux && aux < displays,
        "obs#155: the order must be program, aux senders, displays"
    );

    let pass = body(&video, "static inline void render_aux_senders(void)");
    for needle in [
        "aux_render_callbacks",
        "gs_enter_context(",
        "gs_leave_context(",
    ] {
        assert!(
            pass.contains(needle),
            "obs#155: render_aux_senders lacks `{needle}`"
        );
    }

    let api = read("vendor/obs-studio/libobs/obs.h");
    for needle in [
        "EXPORT void obs_add_aux_render_callback(void (*render)(void *param), void *param);",
        "EXPORT void obs_remove_aux_render_callback(void (*render)(void *param), void *param);",
        "EXPORT bool obs_aux_render_should_skip(uint32_t render_divisor, uint32_t frame_counter, uint64_t ewma_ns,",
    ] {
        assert!(api.contains(needle), "obs#155: obs.h lacks `{needle}`");
    }

    let core = code(&read("vendor/obs-studio/libobs/obs.c"));
    let gate = body(&core, "bool obs_aux_render_should_skip(");
    assert!(
        gate.contains(
            "obs_aux_pass_should_skip(render_divisor, frame_counter, ewma_ns, elapsed, interval,"
        ),
        "obs#155: obs_aux_render_should_skip must decide with the pure header function"
    );
    assert!(
        !gate.contains("last_tick_total"),
        "obs#155: the aux pass knows its place in the tick; the previous tick's total holds the Multiview"
    );
}

/// The filter renders and sends from the aux pass; its video_render only passes the picture through.
#[test]
fn the_ndi_filter_sends_from_the_aux_pass_not_from_a_display() {
    let filter = code(&read("vendor/distroav/src/ndi-filter.cpp"));

    let render = body(&filter, "void ndi_filter_render_video(void *data");
    for banned in [
        "ring->stage",
        "ring->begin",
        "gs_texrender_begin",
        "obs_aux_sender_should_skip",
        "ndi_filter_raw_video",
    ] {
        assert!(
            !render.contains(banned),
            "obs#155: ndi_filter_render_video still has `{banned}`: the output would follow the display that draws the scene"
        );
    }
    assert!(
        render.contains("obs_source_skip_video_filter(f->obs_source);"),
        "obs#155: ndi_filter_render_video must still pass the picture through"
    );

    // The pass holds its own references: it draws the scene outside the scene's filter chain.
    let pass = body(&filter, "void ndi_filter_aux_render(void *data)");
    for needle in [
        "obs_weak_source_get_source(f->weak_parent)",
        "obs_filter_get_target_ref(parent, f->obs_source)",
        "ndi_filter_aux_render_held(f, target, parent);",
        "obs_source_release(target);",
        "obs_source_release(parent);",
    ] {
        assert!(
            pass.contains(needle),
            "obs#155: ndi_filter_aux_render lacks `{needle}`"
        );
    }
    let aux = body(&filter, "static void ndi_filter_aux_render_held(");
    for needle in [
        "obs_aux_render_should_skip(f->render_divisor, f->render_frame_counter, f->render_ewma_ns,",
        "f->ring->begin(ndi_filter_sink(f))",
        "f->ring->stage(",
        "gs_texrender_begin(f->texrender",
        // An async input below the filter gets this tick's frame with no display drawing it.
        "obs_source_prepare_async_video(parent);",
        // The empty frame of an invalid filter goes out once on the change, not every tick.
        "if (!f->sent_invalid) {",
        // It draws from the held references, never the filter's raw parent/target fields.
        "obs_filter_render_target(parent, target);",
    ] {
        assert!(
            aux.contains(needle),
            "obs#155: ndi_filter_aux_render_held lacks `{needle}`"
        );
    }
    for raw in [
        "obs_filter_get_parent(",
        "obs_filter_get_target(",
        "obs_source_skip_video_filter(",
        "is_filter_valid(",
    ] {
        assert!(
            !aux.contains(raw) && !pass.contains(raw),
            "obs#155: the pass reads `{raw}`: another thread may free what it points to"
        );
    }
    let begin = aux.find("f->ring->begin(ndi_filter_sink(f))").unwrap();
    let prepare = aux.find("obs_source_prepare_async_video(parent);").unwrap();
    let draw = aux.find("gs_texrender_begin(f->texrender").unwrap();
    assert!(
        begin < prepare && prepare < draw,
        "obs#155: the async frame is prepared on a tick that renders, before the draw"
    );

    let create = body(
        &filter,
        "void *ndi_filter_create(obs_data_t *settings, obs_source_t *obs_source)",
    );
    assert!(
        create.contains("obs_add_aux_render_callback(ndi_filter_aux_render, f);"),
        "obs#155: the video filter must register its aux pass"
    );
    let destroy = body(&filter, "void ndi_filter_destroy(void *data)");
    let off = destroy
        .find("obs_remove_aux_render_callback(ndi_filter_aux_render, f);")
        .expect("obs#155: ndi_filter_destroy must unregister the aux pass");
    let ring = destroy
        .find("f->ring->destroy();")
        .expect("obs#155: no ring destroy");
    assert!(
        off < ring,
        "obs#155: unregister the pass before the ring it stages into is destroyed"
    );

    // A video sender attaches to its scene (the pass's weak reference and the scene shown, as a
    // projector shows it) on filter_add, and detaches on filter_remove and in destroy.
    // obs_source_restore_filters calls filter_remove / filter_add for the filters it drops / creates.
    let attach = body(
        &filter,
        "static void ndi_filter_attach(ndi_filter_t *f, obs_source_t *parent)",
    );
    for needle in [
        "obs_source_inc_showing(parent);",
        "f->weak_parent = obs_source_get_weak_source(parent);",
    ] {
        assert!(
            attach.contains(needle),
            "obs#155: ndi_filter_attach lacks `{needle}`"
        );
    }
    // The showing is taken before the weak reference is published, outside parent_mutex: a
    // detach on another thread then only finds a reference whose showing exists.
    let inc = attach.find("obs_source_inc_showing(parent);").unwrap();
    let lock = attach
        .find("pthread_mutex_lock(&f->parent_mutex);")
        .expect("obs#155: ndi_filter_attach takes parent_mutex");
    assert!(
        inc < lock,
        "obs#155: ndi_filter_attach must show the scene before it publishes the weak reference, outside parent_mutex"
    );
    // An attach that lost to another one gives back the showing it took.
    let lost = attach
        .find("if (!attached)")
        .expect("obs#155: ndi_filter_attach has no branch for a lost attach");
    assert!(
        attach[lost..].contains("obs_source_dec_showing(parent);"),
        "obs#155: a lost attach must give back the showing it took"
    );
    let detach = body(&filter, "static void ndi_filter_detach(ndi_filter_t *f)\n{");
    for needle in [
        "obs_source_dec_showing(parent);",
        "obs_weak_source_release(weak);",
    ] {
        assert!(
            detach.contains(needle),
            "obs#155: ndi_filter_detach lacks `{needle}`"
        );
    }
    let add = body(&filter, "void ndi_filter_add(void *data, obs_source_t *");
    assert!(
        add.contains("ndi_filter_attach(f, parent);"),
        "obs#155: a sender attaches to its scene on filter_add"
    );
    let remove = body(&filter, "void ndi_filter_remove(void *data, obs_source_t *");
    assert!(
        remove.contains("ndi_filter_detach(f);"),
        "obs#155: a removed sender gives its scene's showing back"
    );
    // The tick never follows the parent itself: that would read the filter's raw parent pointer,
    // which the UI thread may free. obs_source_restore_filters calls filter_add / filter_remove.
    let tick = body(&filter, "void ndi_filter_tick(void *data, float)");
    for banned in [
        "obs_filter_get_parent(",
        "ndi_filter_attach(",
        "ndi_filter_detach(",
    ] {
        assert!(
            !tick.contains(banned),
            "obs#155: ndi_filter_tick has `{banned}`: the raw parent may be freed under it"
        );
    }
    let src = code(&read("vendor/obs-studio/libobs/obs-source.c"));
    let restore = body(
        &src,
        "void obs_source_restore_filters(obs_source_t *source, obs_data_array_t *array)",
    );
    for needle in [
        "filter->info.filter_remove(filter->context.data, source);",
        "filter->info.filter_add(filter->context.data, source);",
    ] {
        assert!(
            restore.contains(needle),
            "obs#155: obs_source_restore_filters lacks `{needle}`: undo/redo of a paste leaves a sender detached"
        );
    }
    assert!(
        destroy.contains("ndi_filter_detach(f);"),
        "obs#155: a sender dropped without filter_remove gives the showing back in destroy"
    );
}
