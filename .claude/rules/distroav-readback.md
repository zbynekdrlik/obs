---
paths:
  - "vendor/distroav/src/stage-ring.hpp"
  - "vendor/distroav/src/preview-output.cpp"
  - "vendor/distroav/src/ndi-filter.cpp"
  - "tests/vendored/tests/ndi_stage_ring_122.rs"
  - "vendor/obs-studio/libobs/obs-source.c"
  - "tests/vendored/tests/scene_ndi_output_pass_155.rs"
  - "tests/aux-pass/**"
---

# DistroAV GPU readback (NDI preview output, ndi_filter senders)

- Never `gs_stage_texture` + `gs_stagesurface_map` of the same surface in one tick, and never memcpy a frame out of a mapped stagesurface, on the graphics thread. On Linux/GL that is glGetTexImage into a PBO plus an immediate glMapBuffer: the map waits for the GPU, and the canvas memcpy runs inside the program render. On strih-snv it took the program to 23 ms of 33 ms (obs#122, camera-box#1569: perf showed 58 % `__memmove_avx512` on `libobs: graphic`).
- obs#155: `ndi_filter` renders, stages and sends only in `ndi_filter_aux_render` (the libobs aux pass, once a tick). Its `video_render` only passes the picture through (`obs_source_skip_video_filter`). Never stage or send from `video_render`: the output would follow the display that draws the scene (the Multiview's 15 fps, or nothing). Register the pass in create, and remove it in destroy before `ring.destroy()`.
- obs#155: the pass draws its scene outside the scene's filter chain, so it never reads the filter's raw parent/target: the parent comes from a weak reference taken in `filter_add`, the target from `obs_filter_get_target_ref` (under the parent's filter lock), and it draws with `obs_filter_render_target`, which marks the parent `rendering_filter` as `obs_source_render_filters` does (else a processing filter below the sender re-runs the whole chain from the top). The sender attaches to its scene (weak ref + showing) on `filter_add`, detaches on `filter_remove` and in destroy (idempotent). The fork's `obs_source_restore_filters` (undo/redo of a filter paste) now calls `filter_remove` for a filter it drops and `filter_add` for one it creates; never follow the parent from the filter's tick instead, since that reads the raw parent pointer. The sender's pass (`ndi_filter_aux_render_held`) calls `obs_source_prepare_async_video(parent)` on a tick that renders, after `ring->begin`. An async input below the filter otherwise keeps a stale frame when no display draws it (`tests/aux-pass`, real libobs, checks it by pixel readback).
- A low-priority sender reads back through `cb_stage_ring` (`stage-ring.hpp`). Call `begin(video_out)` BEFORE the texrender: false means skip the tick, render included. Then call `stage(tex, ts)`. The ring maps a slot only once it is 2+ ticks old; its worker thread does the copy, and a later `begin()` unmaps the slot on the graphics thread.
- Teardown order: remove the render callback, then `ring.destroy()` (inside the graphics context), then close the video_output. The worker copies into that video_output. A size change goes through `ring.resize()`, which drains the ring, before the video_output is closed and reopened.
- The `ndi-stage-ring '<name>': staged= sent= skipped_busy= queue_full= map_fail= map_us_max= copy_us_max= (obs#122)` line is per sender, every 10 s. A rising skipped_busy means the copy worker is slower than the tick.
- `tests/vendored/tests/ndi_stage_ring_122.rs` compiles the ring against stub gs_* with `-DCB_STAGE_RING_STUBS`. The stubs fail on a map less than 2 ticks after the stage, on a map, unmap or stage off the main thread, and on a copy on it.
- Syntax-check a DistroAV file locally with `g++ -std=gnu++17 -fsyntax-only -fPIC -Wall -Wextra -Wno-missing-field-initializers -Werror $(pkg-config --cflags Qt6Core Qt6Widgets Qt6Gui) -I vendor/obs-studio/libobs -I vendor/obs-studio/build_ubuntu/config -I vendor/obs-studio/frontend/api -I vendor/distroav/src -I vendor/distroav/lib -I vendor/distroav/lib/ndi vendor/distroav/src/<file>.cpp`. The upstream `= {0}` initializers trip `-Wmissing-field-initializers`.
- Gotcha: `ndi-filter.cpp`'s includes have a `#ifdef __linux__` block (`ndi-sender-port.h`). A shared header added there is missing on Windows, and the Windows genlock FAST compile gate goes red (run 46658081029). The ring test checks that the include sits outside any `#if`. On Windows the ring registers a D3D11 device-loss callback that drains it, because a device rebuild releases the mapped staging textures.
