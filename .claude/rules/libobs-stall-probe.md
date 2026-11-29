---
paths:
  - "vendor/obs-studio/libobs/obs-stall-probe*"
  - "vendor/obs-studio/libobs/media-io/video-io.c"
  - "tests/stall-probe/**"
  - "tests/vendored/tests/stall_probe_core_110.rs"
---

# libobs stall probe (obs#110)

- Where the probe measures:
  - receive: `obs_source_output_video`, split into cache_video's lock wait, the locked work (alloc, or a cache free on a format change), the copy and the second lock;
  - `async_tick`: async_mutex wait vs hold;
  - each graphics loop iteration: begin / tick / output / drm / displays / tasks / sleep, `past_deadline` and lagged;
  - the video output thread's raw callbacks. The slowest is named by `sp_name_fn`: the symbol only when dladdr matched the address exactly, else `module+0xoffset`.
  - A static callback is not in `.dynsym`, and dladdr then returns the nearest exported symbol, which is the wrong function.
- Linux only. Windows builds compile every call away.
- The hot threads only read clocks and `getrusage(RUSAGE_THREAD)`, and push an `sp_record` into a lock-free bounded ring (Vyukov MPMC). A full ring drops the record and counts it.
- Never add a log, a format, a lock, a /proc read or an allocation on those threads, or anything inside async_mutex. camera-box's condition: `stall_probe_core_110.rs` pins it by text.
- The helper thread is the only place that formats or writes. Every 100 ms it drains the ring, then samples `/proc/pressure/{memory,cpu,io}` and `/proc/vmstat`.
  - It drains BEFORE it samples, so every drained record ends before the sample that closes its window.
  - It logs at most 20 lines/s. It writes a summary line at stop and every 60 s while the drop or rate-limit counts grow.
- The bar is `OBS_STALL_PROBE_SLOW_MS`, default 20, range 1..1000, read once at `obs_startup`. It is UINT64_MAX while the probe is stopped or not yet armed; every hot site checks it, the lagged-frame trigger too.
- `off_cpu` = the awake wall minus the thread CPU. A graphics iteration leaves its planned `sleep` out. An output_video that hit the drop-cap reads `dropped=cap`, not `alloc=reused`.
- The start line logs getrusage's measured cost (dev1: p50 0.5 us).
- A new line field goes in `sp_format` (obs-stall-probe-core.h). The harness asserts each kind's exact line, so update `every_kind_logs_...`. camera-box parses these lines: name a format change in the hand-off.
- `glibc` declares `RUSAGE_THREAD` and `dladdr` only under `_GNU_SOURCE`, so the header defines the value 1 itself.
- Local real-libobs run: `ninja libobs libobs-opengl` in `build_ubuntu`, then build with gcc:
  ```
  gcc -rdynamic -I libobs -I build_ubuntu/{config,libobs} tests/stall-probe/stall_probe_test.c -L build_ubuntu/libobs -lobs -pthread
  ```
  Run it as `LD_LIBRARY_PATH=build_ubuntu/libobs:build_ubuntu/libobs-opengl xvfb-run -a <bin> libobs/data/`.
- An async video filter's `filter_video` runs under the source's async_mutex inside `async_tick`. A sleeping filter is how the test makes a lock wait deterministic.
