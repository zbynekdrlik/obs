---
paths:
  - "vendor/obs-studio/libobs/obs-async-slots.h"
  - "vendor/obs-studio/libobs/obs-source.c"
  - "vendor/obs-studio/libobs/obs-source-deinterlace.c"
  - "vendor/obs-studio/libobs-opengl/gl-texture2d.c"
  - "vendor/obs-studio/libobs/graphics/graphics.c"
  - "tests/async-slots/**"
  - "tests/vendored/tests/async_frame_slots_171.rs"
  - "tests/gl-upload-bench/**"
---

# Async frames in persistent upload slots (obs#171)

- An async source's cached frame lives in a slot of a persistently mapped GL pixel buffer (`obs-async-slots.h`). `cache_video` takes a slot before it allocates, so `copy_frame_data` writes into GPU-visible memory. `upload_frame_planes` uploads a slot plane with `gs_texture_set_image_from_buffer` (glTexSubImage2D + a fence). Every other frame keeps `gs_texture_set_image`.
- Threads:
  - the source thread only takes and returns slots, under `async_mutex`, and never calls `gs_*`;
  - `async_tick` only plans under `async_mutex` (`async_slots_plan`, no graphics call). `async_slots_finish` runs after the lock: it destroys and makes slots inside the graphics context, then takes `async_mutex` again only for `async_slots_insert` (lock order graphics -> async_mutex, as in the render).
  - Never call `gs_enter_context` or any `gs_*` under `async_mutex` in the pool's code. A wait for the graphics lock (gpu-encode start/stop holds it about 30 ms, obs#103) would then block `cache_video` on the receive thread. The harness fails any GL call made while it holds the lock.
  - the graphics thread polls the fences in `obs_source_update_async_video`.
- A slot made for a layout the pool left between plan and insert does not go in: the pool's `gen` changes on every new layout and when the pool turns off. The caller destroys it.
- A slot is written again only when its frame is unreferenced AND `gpu_done`. `async_slot_return(slot, now)` clears the frame's `prev_frame` (a stale mark pairs the wrong frames in `deinterlace_get_closest_frames`) and starts its idle time.
- Never `obs_source_frame_destroy` a cached frame: a slot frame's `data[0]` is the mapping. Use `async_frame_destroy(source, frame)`. The vendored test `a_slot_frame_goes_back_to_its_pool_never_to_bfree` pins every drop path.
  - `obs_source_release_frame(NULL, frame)` asks the registry of slot frames (`async_slot_frame_known`) first; a slot frame stays out until its source is destroyed. `async_slot_make` adds a slot to the registry and `async_slot_destroy` removes it.
  - Take a reference on a cached frame before `async_mutex` is released (`deinterlace_update_async_video` does): a `free_async_cache` in between drops the last reference and hands the slot back while it is uploaded.
- Cap: `ASYNC_SLOTS_MAX` 8 slots per source and layout. Past the cap, a frame takes the copy.
  - A source with P frames queued needs about P + 3 slots: the queue, the frame on screen, the frame released this tick (its upload stays on the GPU until the next render's poll) and the frame being written. With the default preload and no per-source `genlock_latency_ms`, a genlock source's drop cap is 5 frames (preload 1 + reserve 4), so 8 = 5 + 3. A latency override raises the drop cap (100 ms: 6 + 4 = 10 frames); a deinterlaced source needs one more. Above the cap, frames take the fallback copy and the 10 s line counts them.
  - Read the box's `async-slots '<name>': last 10 s: X frames found no slot, planes uploaded S from a slot / C copied (U do not fit a slot); N of 8 slot(s)` line before you change the cap. The line appears only while X changes or planes are copied for another reason than U, never for a disabled pool.
  - Each slot is pinned memory: 4 MB per 1080p I422 frame. A live slot nobody took for 10 s (`ASYNC_SLOTS_IDLE_NS`) is freed (`idle slots freed`), so a burst's slots do not stay.
- D3D11 returns nullptr / `GS_BUFFER_UPLOAD_FAILED` and Metal has no export. The pool then turns itself off at the first frame, and the process logs one `async-slots: no persistent upload buffer` line (not one per source). A pool that never had a slot logs no destroy line.
- The backend exports are `device_upload_buffer_{create,destroy,get_ptr,gpu_done}` and `device_texture_set_image_from_buffer`, all optional. Never name an optional backend export like a libobs `gs_*` wrapper: dlsym on the backend module also searches libobs, finds the wrapper on a backend that lacks the export, and the wrapper calls itself.
- `gs_texture_set_image_from_buffer` answers `GS_BUFFER_UPLOAD_DONE` / `UNFIT` / `FAILED` (not a bool). UNFIT means the arguments do not fit the texture, found before any GL call: an odd-width UYVY or YUY2 frame (texture row 2w + 2 bytes, line 2w), odd-width NV12 or P010 chroma (NV12 row w + 1 against line w bytes, P010 2w + 2 against 2w). That plane is copied and counted in `uploads_unfit`; the pool stays on.
- Only FAILED (a GL error; D3D11; no export) sets `upload_failed` and stops the buffer path. The next tick turns the pool off and retires its slots, with one `refused an upload from a slot` warning.
- `upload_frame_planes` takes the pool as an argument. The preload frame (`obs_source_show_preloaded_video`, `obs_source_set_video_frame`) is uploaded from another thread outside `async_mutex` with NULL: never call `async_slot_of` or touch the pool's counters there.
- GL: `glBufferStorage(WRITE | READ | PERSISTENT | COHERENT | CLIENT_STORAGE)`, mapped once. libobs-opengl never sets the pixel store. The buffer upload sets `GL_UNPACK_ROW_LENGTH` / `ALIGNMENT 1` and puts back GL's defaults (0 / 4).
- Tests:
  - `tests/vendored/tests/async_frame_slots_171.rs` runs the pool against stub `gs_*` and pins the wiring by text. Its `body()` head must not also match a forward declaration: `obs_source_destroy_defer` has one, so the head ends with `\n{`.
  - `the_pool_header_compiles_in_libobs_without_the_stubs` compiles `obs-internal.h` against a minimal generated `obsconfig.h` (`-I deps/libcaption` too).
    Its system headers need `uthash-dev` (and `libsimde-dev`) on the vendored-tests runner. dev1 has both, so a missing package shows only in CI (dev run 50880089464). To find the packages a libobs header pulls in: `cc -fsyntax-only -H … | grep /usr/include`, then `dpkg -S` each path.
  - `tests/async-slots` is real libobs + libobs-opengl under xvfb (CI: the strih build job). Plain BLEND averages the two fields of ONE frame and never reads the previous frame. Phase 2 therefore uses BLEND_2X with level-coded even rows and black odd rows. One output row parity then shows the previous frame's level, which must trail the current one. Which half the 30 fps output shows varies run to run (0-38 of 120 second halves on dev1), so the test does not count second halves.
  - A second source in `tests/async-slots` sends UYVY 161x90 (texture row 324 bytes, line 322): every slot plane is UNFIT, copied and counted, and the pool must stay on.
- Local runs on dev1 (no root, nothing installed):
  - libobs: `cmake --preset ubuntu-ci -B <scratch> '-DOBS_VERSION_OVERRIDE=32.2.0' -DENABLE_BROWSER=OFF -DENABLE_FRONTEND=OFF -DENABLE_PLUGINS=OFF` in `vendor/obs-studio`, then build. Warnings are errors, as in CI.
  - SDK: `cmake --install <scratch> --prefix <sdk>` (+ `--component Development`). Reinstall after every libobs rebuild before you run `tests/async-slots` again.
  - DistroAV: `cmake --preset ubuntu-ci-x86_64 -B <scratch2> -DCMAKE_PREFIX_PATH=<sdk>` keeps the build out of the tree.
  - `clang-format-17` on dev1 cannot read libobs's `.clang-format`: format by hand (tabs, 120 columns).
- The `obs` account on dev1 cannot open the NVIDIA EGL device (render node permission). The upload bench runs only on llvmpipe there (`-d 1`), where GL work is CPU work: the slot ways drop the graphics thread's `copy` phase, and the conversion's cost moves into `teximage` (the fence flushes).
