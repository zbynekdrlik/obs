---
paths:
  - "vendor/obs-studio/libobs/obs-display-budget.h"
  - "vendor/obs-studio/libobs/obs-display.c"
  - "tests/vendored/tests/obs_display_budget.rs"
  - "tests/vendored/tests/mv_gate_program_first_125.rs"
  - "tests/vendored/tests/mv_audit_emit.rs"
  - "tests/vendored/tests/display_gate_every_display_130.rs"
  - "vendor/obs-studio/frontend/components/Multiview*"
  - "vendor/obs-studio/frontend/components/multiview-split.h"
  - "vendor/obs-studio/frontend/components/DrmOutputView.cpp"
  - "tests/vendored/tests/mv_split_cells_126.rs"
  - "vendor/obs-studio/libobs-opengl/gl-*-egl.c"
  - "vendor/obs-studio/libobs-opengl/gl-egl-common.*"
  - "vendor/obs-studio/libobs/graphics/graphics-imports.c"
  - "tests/vendored/tests/gl_egl_present_*.rs"
  - "vendor/obs-studio/libobs/obs-video.c"
  - "tests/vendored/tests/render_tick_late_163.rs"
  - "vendor/obs-studio/libobs/obs.c"
  - "vendor/distroav/src/ndi-filter.cpp"
  - "tests/vendored/tests/scene_ndi_output_pass_155.rs"
  - "tests/aux-pass/**"
---

# The display gate (render_display, obs-display-budget.h)

- obs#130: EVERY display goes through the gate, not only the Multiview. A display with `render_divisor <= 1` (main-window preview/program, a projector) uses effective divisor 1: no cadence skip, only the budget and the floor. All displays measure EWMA + peak.
- obs#130: at most ONE over-budget (floor-forced) render per tick across all displays (`obs_display_floor_defer`, token `obs->video.display_forced_tick_ns` = the tick's `graphics_frame_start_ns`). A floor render that would overrun the whole interval waits too. Both wait only below `obs_display_hard_max_skips` = 2 * max_skips + 1 (30 fps: >= 7.5 fps worst case). Without the token the floors of all displays fire on the same tick.
- obs#130: a vsync display (the fullscreen program projector, imag's HDMI IMAG) is a program picture, never gated. Non-MV displays log `display-audit: id= ... rendered_fps= floor_fps= min_fps= ... deferred=` every ~5 s; `multiview-audit:` ends ` mv_deferred=%u`.

- obs#163 (owner, 21.12.2026): thread priorities stay at v0.4.90's. No nice for the graphics thread or any other as a fix for a loss; that needs the owner's go and the box's `measure history` rows. Test: `thread_priority_frozen_163.rs`.
- obs#163: a 35.3 ms program tick with `sleep` left is NOT a slow display. It is the genlock deadline walking (33.3 + the 2 ms slew cap). `genlock_next_deadline` aims at the grid point nearest the due slot; aiming at the next one after NOW walked a late tick forward across a whole slot, one skipped frame on every input at once. Read `sleep=` before blaming the Multiview. A late tick starts the next one at once and catches up. Test: `render_tick_late_163.rs`.
- The stall probe's `displays=` also holds the aux senders' pass (obs#155), so it is larger than the slowest display's draw + swap.

- Owner rule (1.12.2026, camera-box#1569): a low-priority branch (the Multiview projector, the aux senders) lowers its fps and never delays the program tick. ~15 fps is fine, a few fps is not.
- The projector path (`render_display`) uses `obs_display_should_skip_k`, and four things feed it:
  - the cost: `obs_display_mv_cost_ns(ewma, render_peak_ns)`;
  - the budget: 70 % of the interval;
  - the floor: `obs_display_max_consecutive_skips(interval)`, 1 on a 30 fps canvas and 3 on 60 fps, so the MV renders at >= ~15 fps;
  - the floor is checked before the cadence skip.
- obs#155: a scene's NDI output (`ndi_filter`: Grading, interkom) no longer renders inside a display. It renders and sends from the aux pass (`obs_add_aux_render_callback`), which `obs_graphics_thread_loop` runs after `output_frames()` (and the DRM hand-off) and before `render_displays()`. So the order under load is program, then the senders, then the displays: the displays' gate reads `graphics_frame_start_ns`, so it counts the pass as time already spent. The pass's gate is `obs_aux_render_should_skip` -> the pure `obs_aux_pass_should_skip` (obs-display-budget.h): the tick's elapsed time only, 90 %, the sender's effective divisor, K=3. Never `last_tick_total` there: it holds the Multiview. Each sender keeps its scene showing (`obs_source_inc_showing` on `filter_add`), as a projector does.
- obs#155 measured (strih-snv, 3 cameras, Grading + interkom, obs#163): `avgRenderTime` 13-18 ms up to v0.4.86, 22-27 ms since v0.4.87, and the Multiview at 15-21 fps instead of ~29. The stall-probe's `displays` stage includes the pass: with `display=none` all of it is the pass (~17 ms, user CPU).
- obs#155 cost: every enabled video `ndi_filter` renders its scene every tick, whether or not a receiver is connected or a display shows the scene, and it comes before the Multiview in the budget. Disabling a sender stops its render, but its scene stays showing until the filter is removed (`filter_remove` gives the showing back). The DRM HDMI Multiview is the exception to the order: it renders in `obs_drm_output_on_frame()`, before the pass, so on a box with the HDMI Multiview active the senders' `elapsed` holds it and they yield to it. Its own gate reads `last_tick_total`, which now holds the senders, so it also yields more often than in issue 1346's measurement.
- The DRM output's HDMI Multiview still uses `obs_aux_sender_should_skip_excluding` (EWMA, 90 %, K=3, `max(elapsed, last_tick_total - self)`). Moving it needs its own peak field and a check of issue 1346's 30 fps HDMI MV.
- The floor beats the budget too: a forced render can run its tick late (a 35 ms spike on a 33 ms tick), and the tick after it is always MV-free. That is the owner trade-off (~15 fps). Below 30 fps the floor is canvas / 2, so 12.5 fps at 25 fps. Only the Multiview sets a render divisor (`OBSProjector.cpp`, `if (isMultiview)`), so only it takes the cadence/`multiview-audit` path.
- Why the EWMA alone fails: on strih a 22 ms EWMA plus 7 ms pre_mv fit the 90 % budget, so the MV rendered every tick. Its 35 ms spikes then pushed the program late, and the JXS inputs logged dropped_due (obs#125).
- The `multiview-audit:` line's `floor=` is `min(floor(target), floor(guaranteed))`, the guaranteed rate being canvas / (max skips + 1). camera-box's consumers classify `rendered_fps` against that value. New fields go at the END of the format string as a separate literal (`" mv_peak_ms=%.2f"`): `mv_audit_emit.rs` matches the old string up to its closing quote.
- A replay harness must count the warm-up render. Cost 0 renders on tick 1, before the cadence skip.
- Syntax-check: `gcc -std=gnu11 -fsyntax-only -Wall -Wextra -Werror -Wno-unused-parameter -Wno-sign-compare -Wno-missing-field-initializers -I vendor/obs-studio/libobs -I vendor/obs-studio/deps/libcaption -I vendor/obs-studio/build_ubuntu/{config,libobs} vendor/obs-studio/libobs/obs-display.c`.
- obs#126: the frontend Multiview splits its cells over two renders when its full cost EWMA is > 11.1 ms (joins again < 8.3 ms; `multiview-split.h`, pure, tested by `mv_split_cells_126.rs`). Split = one persistent `gs_texrender`, no clear, only the due cells (even slots on phase 0; odd slots + preview on phase 1; program every render), then a blit with framebuffer sRGB and blending off (GL: `gs_effect_set_texture` skips the sRGB decode, so the copy is bit-exact). A full redraw runs on a new/resized texture and after `Update()`. Each cell repaints its own opaque frame + background before its picture and label, so a pass without a clear never stacks the translucent label boxes. `mv_cells` on the audit line then reads the per-render share; the mode change logs `multiview: split cells over N render(s)`. The gate is unchanged; it just sees half the cost.
- obs#126 review: the per-render step is `mv_split_finish` / `mv_split_full` on one `mv_split_state`, so the harness replays render sequences. The program cell + label (`everyRenderNs`) are drawn on every render, and the "previous half" leaves them out, or the split cost counts them twice. The 8-bit `GS_RGBA` texrender stands in only for an sRGB swapchain: D3D11 uses `GS_CS_SRGB_16F` / scRGB on 10-bit/HDR screens (`get_next_space`), so the split is off there (`gs_get_color_space() == GS_CS_SRGB`). The DRM HDMI Multiview (`DrmOutputView.cpp`) calls `SetSplitAllowed(false)`: it has its own aux-sender gate and outer texrender. Clear a texrender that gets blitted with blending off to alpha 1, or the letterbox comes out translucent on an ARGB window.
- Local syntax check of Multiview.cpp (the frontend is not built in build_ubuntu): a stub `widgets/OBSBasic.hpp` (QApplication include, `Str`, the 3 OBSBasic methods) plus `-I /usr/include/x86_64-linux-gnu/qt6{,/QtCore,/QtGui,/QtWidgets} -fPIC`.
- Gotcha: the Windows workflows (`windows-genlock-fast.yml`, `windows-genlock.yml`) text-gate obs-display.c, the gate call and the budget line, after whitespace normalization. A gate change must update those `[regex]::Escape('...')` lines too, or Windows FAST fails in "Assert" (run 46716253370).
- Vsync on a present (camera-box#1107, `gl_egl_present_vsync_1107.rs`, `gl_egl_present_vsync_observability_1146.rs`): at most ONE vsynced present per tick, because each blocks until the vertical blank. The flag lives on the graphics device, not on the swap chain, so it is set again before every present.
- A graphics function that exists only in the GL backend is imported with `GRAPHICS_IMPORT_OPTIONAL`, and its caller checks for NULL. `GRAPHICS_IMPORT` makes the whole D3D11 backend fail to load on Windows, and no Linux test sees it.
