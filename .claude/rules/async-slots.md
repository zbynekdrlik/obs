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
  - the source thread only takes and returns slots, under `async_mutex`, and never calls `gs_*` (the harness fails a GL call outside the graphics context);
  - the graphics thread makes and frees slots in `async_tick` (inside the context, under `async_mutex`, like `set_async_texture_size`) and polls the fences in `obs_source_update_async_video`.
- A slot is written again only when its frame is unreferenced AND `gpu_done`. Nothing else frees a slot.
- Never `obs_source_frame_destroy` a cached frame: a slot frame's `data[0]` is the mapping. Use `async_frame_destroy(source, frame)`. The vendored test `a_slot_frame_goes_back_to_its_pool_never_to_bfree` pins every drop path.
- Cap: `ASYNC_SLOTS_MAX` 8 slots per source and layout. Past the cap, a frame takes the copy.
  - A genlock delay line deeper than about 6 frames needs more slots.
  - Read the box's `async-slots '<name>': ... N of 8 slot(s) ..., X frames found no slot, planes uploaded S from a slot / C copied` lines before you change the cap.
  - Each slot is pinned memory: 4 MB per 1080p I422 frame.
- D3D11 returns nullptr / false and Metal has no export. The pool then turns itself off at the first frame (one `no persistent upload buffer` line per source).
- GL: `glBufferStorage(WRITE | READ | PERSISTENT | COHERENT | CLIENT_STORAGE)`, mapped once. libobs-opengl never sets the pixel store. The buffer upload sets `GL_UNPACK_ROW_LENGTH` / `ALIGNMENT 1` and puts back GL's defaults (0 / 4).
- Tests:
  - `tests/vendored/tests/async_frame_slots_171.rs` runs the pool against stub `gs_*` and pins the wiring by text. Its `body()` head must not also match a forward declaration: `obs_source_destroy_defer` has one, so the head ends with `\n{`.
  - `tests/async-slots` is real libobs + libobs-opengl under xvfb (CI: the strih build job). Blend deinterlacing averages the two fields of ONE frame, so uniform frames stay uniform. The previous frame shows only in the plane counts (about 6 per tick instead of 3).
- Local runs on dev1 (no root, nothing installed):
  - libobs: `cmake --preset ubuntu-ci -B <scratch> '-DOBS_VERSION_OVERRIDE=32.2.0' -DENABLE_BROWSER=OFF -DENABLE_FRONTEND=OFF -DENABLE_PLUGINS=OFF` in `vendor/obs-studio`, then build. Warnings are errors, as in CI.
  - SDK: `cmake --install <scratch> --prefix <sdk>` (+ `--component Development`).
  - DistroAV: `cmake --preset ubuntu-ci-x86_64 -B <scratch2> -DCMAKE_PREFIX_PATH=<sdk>` keeps the build out of the tree.
- The `obs` account on dev1 cannot open the NVIDIA EGL device (render node permission). The upload bench runs only on llvmpipe there (`-d 1`), where GL work is CPU work: the slot ways drop the graphics thread's `copy` phase, and the conversion's cost moves into `teximage` (the fence flushes).
