//! obs#126 (camera-box#1569): the 17-cell strih Multiview costs ~22 ms EWMA with ~35 ms spikes.
//! The #125/#130 gate can only skip or run the whole MV callback, so one spike still lands on one
//! program tick. The Multiview now splits its cells over two renders into one persistent texture:
//! even scene slots on phase 0, odd slots + the preview big cell on phase 1, the cheap program big
//! cell every render. It splits only when the full-MV cost EWMA is above 1/3 of the ~30 fps cell
//! slot (11.1 ms) and goes back to one part below 1/4 (8.3 ms), so a cheap MV (imag) is unchanged.
//!
//! The pure pieces live in `frontend/components/multiview-split.h` and are compiled here as is.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const MULTIVIEW_CPP: &str = "vendor/obs-studio/frontend/components/Multiview.cpp";
const MULTIVIEW_HPP: &str = "vendor/obs-studio/frontend/components/Multiview.hpp";

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#126: read {rel}: {e}"))
}

/// Whitespace-normalised text, so the order checks survive clang-format.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn body_of(src: &str, signature: &str) -> String {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#126: `{signature}` not found"));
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
    panic!("obs#126: unbalanced body for `{signature}`");
}

const HARNESS_C: &str = r#"
#include "multiview-split.h"
#include <stdio.h>

#define MS 1000000ULL
#define FAIL(...) do { fprintf(stderr, "FAIL: " __VA_ARGS__); fprintf(stderr, "\n"); return 1; } while (0)

/* one render of a layout with `slots` scene slots, `populated` of them live, plus the preview */
static unsigned heavy_draws(size_t slots, size_t populated, uint32_t phase, uint32_t parts, bool full,
                            unsigned *drawn)
{
    unsigned n = 0;
    for (size_t i = 0; i < slots; i++) {
        if (mv_split_scene_due(i, phase, parts, full)) {
            if (i < populated)
                n++;
            drawn[i]++;
        }
    }
    if (mv_split_preview_due(phase, parts, full)) {
        n++;
        drawn[slots]++;
    }
    return n;
}

int main(void)
{
    /* the thresholds: 1/3 and 1/4 of the ~30 fps cell slot */
    if (MV_SPLIT_ON_NS != 11111111ULL || MV_SPLIT_OFF_NS != 8333333ULL)
        FAIL("thresholds %llu/%llu", (unsigned long long)MV_SPLIT_ON_NS, (unsigned long long)MV_SPLIT_OFF_NS);

    /* hysteresis: strih's 22 ms splits; 10 ms keeps the current mode; 8 ms joins */
    if (mv_split_parts(1, 22 * MS) != 2) FAIL("22 ms from one part must split");
    if (mv_split_parts(2, 10 * MS) != 2) FAIL("10 ms while split must stay split");
    if (mv_split_parts(2, 8 * MS) != 1) FAIL("8 ms while split must join");
    if (mv_split_parts(1, 10 * MS) != 1) FAIL("10 ms from one part must stay one part (imag)");
    if (mv_split_parts(1, MV_SPLIT_ON_NS) != 1) FAIL("exactly ON must not split");
    if (mv_split_parts(2, MV_SPLIT_OFF_NS) != 2) FAIL("exactly OFF must not join");
    if (mv_split_parts(1, 0) != 1) FAIL("no measurement yet = one part");

    /* the full cost: one part = this render, two parts = this half + the previous half */
    if (mv_split_full_cost(1, 7 * MS, 5 * MS) != 7 * MS) FAIL("one-part full cost");
    if (mv_split_full_cost(2, 7 * MS, 5 * MS) != 12 * MS) FAIL("two-part full cost");

    /* EWMA: the first sample seeds it, then 1/8 steps */
    if (mv_split_ewma(0, 16 * MS) != 16 * MS) FAIL("ewma seed");
    if (mv_split_ewma(16 * MS, 24 * MS) != 17 * MS) FAIL("ewma step %llu", (unsigned long long)mv_split_ewma(16 * MS, 24 * MS));

    /* strih: 18 slots, 17 live, + preview. No render draws more than ceil((17+1)/2) = 9 heavy items,
     * and every slot and the preview is drawn at least once in any 2 consecutive renders. */
    for (uint32_t start = 0; start < 2; start++) {
        unsigned drawn[19] = {0};
        uint32_t phase = start;
        for (int r = 0; r < 2; r++) {
            unsigned n = heavy_draws(18, 17, phase, 2, false, drawn);
            if (n > 9) FAIL("phase %u draws %u heavy items, more than 9", phase, n);
            phase = mv_split_next_phase(phase, 2);
        }
        for (int i = 0; i < 19; i++)
            if (drawn[i] != 1) FAIL("start %u: item %d drawn %u times over 2 split renders", start, i, drawn[i]);
    }

    /* one part, or a full redraw: every item, every render */
    for (int mode = 0; mode < 2; mode++) {
        unsigned drawn[19] = {0};
        unsigned n = heavy_draws(18, 17, 1, mode == 0 ? 1 : 2, mode == 1, drawn);
        if (n != 18) FAIL("mode %d: %u heavy items, want 18", mode, n);
        for (int i = 0; i < 19; i++)
            if (drawn[i] != 1) FAIL("mode %d: item %d drawn %u times", mode, i, drawn[i]);
    }

    /* the phase only alternates while split */
    if (mv_split_next_phase(0, 2) != 1 || mv_split_next_phase(1, 2) != 0) FAIL("split phase must alternate");
    if (mv_split_next_phase(1, 1) != 0) FAIL("one part resets the phase");

    printf("ok\n");
    return 0;
}
"#;

#[test]
fn the_split_draws_at_most_half_the_cells_and_refreshes_every_cell_in_two_renders_126() {
    let dir = std::env::temp_dir().join(format!("obs126-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("h.c");
    let bin = dir.join("h");
    fs::write(&src, HARNESS_C).unwrap();
    let out = Command::new("cc")
        .args([
            "-std=gnu17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Werror",
            "-I",
        ])
        .arg(root().join("vendor/obs-studio/frontend/components"))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#126: a C compiler (cc) is required -- this gate never skips");
    assert!(
        out.status.success(),
        "obs#126: the harness does not compile:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#126: run the harness");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "obs#126: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "ok");
}

#[test]
fn the_multiview_renders_the_due_cells_into_one_texture_and_blits_it_126() {
    let hpp = read(MULTIVIEW_HPP);
    assert!(
        hpp.contains("gs_texrender_t *splitTex = nullptr;"),
        "{MULTIVIEW_HPP}: obs#126 the persistent split texture is gone"
    );
    let cpp = read(MULTIVIEW_CPP);
    assert!(
        cpp.contains("#include \"multiview-split.h\""),
        "{MULTIVIEW_CPP}: obs#126 does not use the pure split pieces"
    );
    let render = squash(&body_of(
        &cpp,
        "void Multiview::Render(uint32_t cx, uint32_t cy)",
    ));
    for needle in [
        "mv_split_scene_due(i, splitPhase, splitParts, fullRedraw)",
        "mv_split_preview_due(splitPhase, splitParts, fullRedraw)",
        "gs_texrender_reset(splitTex);",
        "gs_texrender_begin(splitTex, cx, cy)",
        "gs_texrender_end(splitTex);",
        "gs_draw_sprite(gs_texrender_get_texture(splitTex), 0, cx, cy);",
        "splitPhase = mv_split_next_phase(splitPhase, splitParts);",
        "mv_split_full_cost(splitParts, cellSumNs, splitPrevPartNs)",
        "mv_split_parts(splitParts, splitCostEwmaNs)",
    ] {
        assert!(
            render.contains(needle),
            "{MULTIVIEW_CPP}: obs#126 Render() lost `{needle}`"
        );
    }
    // a full redraw clears the texture and repaints the background; a split pass does neither
    let full = render
        .find("if (fullRedraw) {")
        .expect("obs#126: the full-redraw branch is gone");
    let clear = render
        .find("gs_clear(GS_CLEAR_COLOR")
        .expect("obs#126: the texture clear is gone");
    assert!(
        full < clear,
        "obs#126: the texture clear must sit under the full-redraw branch"
    );
    // the program big cell is drawn on every render, never gated by the phase
    assert!(
        render.contains("timeDraw(\"program\", [&] { obs_render_main_texture(); });"),
        "{MULTIVIEW_CPP}: obs#126 the program big cell must stay ungated"
    );
    // the mode change is logged
    assert!(
        cpp.contains("multiview: split cells over %u render(s) (full cost %.2f ms)"),
        "{MULTIVIEW_CPP}: obs#126 the split mode change is not logged"
    );
    // Update() forces a full redraw; the destructor frees the texture inside the graphics context
    let update = squash(&body_of(
        &cpp,
        "void Multiview::Update(MultiviewLayout multiviewLayout, bool drawLabel, bool drawSafeArea)",
    ));
    assert!(
        update.contains("splitNeedsFull = true;"),
        "{MULTIVIEW_CPP}: obs#126 Update() must force a full redraw of the split texture"
    );
    let dtor = squash(&body_of(&cpp, "Multiview::~Multiview()"));
    let enter = dtor.find("obs_enter_graphics();").unwrap();
    let destroy = dtor
        .find("gs_texrender_destroy(splitTex);")
        .expect("obs#126: the destructor leaks the split texture");
    let leave = dtor.find("obs_leave_graphics();").unwrap();
    assert!(
        enter < destroy && destroy < leave,
        "obs#126: the texture must be freed inside the graphics context"
    );
}
