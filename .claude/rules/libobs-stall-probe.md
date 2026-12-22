---
paths:
  - "vendor/obs-studio/libobs/obs-stall-probe*"
  - "vendor/obs-studio/libobs/media-io/video-io.c"
  - "tests/stall-probe/**"
  - "tests/vendored/tests/stall_probe_core_110.rs"
  - "tests/vendored/tests/display_probe_split_132.rs"
  - "tests/gl-upload-bench/**"
---

# libobs stall probe (obs#110)

- Where the probe measures:
  - receive: `obs_source_output_video`, split into cache_video's lock wait, the locked work (alloc, or a cache free on a format change), the copy and the second lock;
  - `async_tick`: async_mutex wait vs hold;
  - each graphics loop iteration: begin / tick / output / drm / displays / tasks / sleep, `past_deadline` and lagged. Since obs#155 `displays` also holds the aux senders' pass (`render_aux_senders`, the scene NDI outputs), which runs right before `render_displays()`; the line's format did not change;
  - obs#132: inside displays, the iteration's SLOWEST display (`display=<id>|mv<id>|none`) with `make_current` (gs_load_swapchain), `resize`, `draw`, `swap` (gs_present), plus the shared `ctx` enter/leave. Pure pieces: `struct obs_display_probe` / `obs_display_probe_note` in obs-display-budget.h, reset per iteration in `render_displays()`, slots `SP_GR_DISP_*` (8..12), id in GRAPHICS `value[1]`;
  - the video output thread's raw callbacks. The slowest is named by `sp_name_fn`: the symbol only when dladdr matched the address exactly, else `module+0xoffset`.
  - A static callback is not in `.dynsym`, and dladdr then returns the nearest exported symbol, which is the wrong function.
- Linux only. Windows builds compile every call away.
- The hot threads only read clocks and `getrusage(RUSAGE_THREAD)`, and push an `sp_record` into a lock-free bounded ring (Vyukov MPMC). A full ring drops the record and counts it.
- Never add a log, a format, a lock, a /proc read or an allocation on those threads, or anything inside async_mutex. camera-box's condition: `stall_probe_core_110.rs` pins it by text.
- The helper thread is the only place that formats or writes. Every 100 ms it drains the ring, then samples `/proc/pressure/{memory,cpu,io}` and `/proc/vmstat`.
  - It drains BEFORE it samples, so every drained record ends before the sample that closes its window.
  - obs#163: only a loud record gets its own line (`sp_loud`: a lagged graphics tick, or a stall of at least twice the bar), at most 20 lines/s. Every 5 s one `stall-probe: last 5.0 s, over 20.0 ms: graphics loop 108 (worst 31.20ms), ...; N logged singly` line counts all records, followed by the worst record of each kind that got no line of its own (quiet, or over the cap), in the old line format. So count slow iterations from the summary, never from single lines.
  - It writes a counts line at stop and every 60 s while the drop or rate-limit counts grow.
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
- obs#163: a lagged render tick can have no `stall-probe: graphics loop` line at all. The probe logs at most 20 lines/s (its `not logged (over 20 lines/s)` counter). Before v0.4.99 ordinary slow records used them up; since then only loud ones count, and the 5 s summary counts every record. Count lagged ticks from `program-render-audit ... lagged=`, and per camera from consumed + dropped_due over the audit window's slots: one lagged tick = one copy and one gap on every grid-release camera. In a graphics line, `past_deadline` of a tick that did not sleep is how far its end ran past the NEXT tick's deadline, not how late it started.
- Box reads cost the box: a grep over a 1 GB OBS log on strih-snv during a show cost the program JPEG XS output 4 frames (obs#163, 21.12.2026). Run reads under `nice -n 19`, on the current log, with a time window. It happened again the same day under `nice -n 19` with the idle I/O class: a read of all ten logs (2.4 GB) cost 22 frames. So the size is what costs, not the priority: never a whole old log, one log and one window per read, and leave the minutes of the read out of any count.
- obs#163: `tests/gl-upload-bench` times libobs's GL upload of four 1080p I422 inputs call by call, and the same with one change at a time (`-w`). It runs headless on a box (EGL device, no root, about 90 s; CPU 0 only on strih, where its helper threads share that one CPU, so its wall times there hold scheduling and only the CPU times compare). On strih-snv every way costs 2.3-2.7 ms of CPU per input because the box's memory is saturated, and so does a plain 4 MB `memcpy`. Compare it with a plain copy before blaming a GL call. CI only compiles it (vendored-tests job). obs#171 added ways 7 and 8 (the decoder writes a persistent slot; the timed thread only runs glTexSubImage2D from it plus a fence) and a `decoder` line per way with the other thread's time per input frame.
- obs#163: how to find what delays the JPEG XS inputs on a box (strih-snv, 22.12.2026). A 5 s average hides it: the late frames came in bursts on a 2 s clock. Steps that worked, all from CPU 0 and read only:
  1. bpftrace: a uprobe on `obs_source_output_video` (thread `jxs-source`) prints now minus the frame's timestamp (offset 104 in `obs_source_frame`); look at the times of the late frames, not at their share.
  2. bpftrace on `sched_switch`: CPU time per comm and 100 ms on OBS's CPUs, folded over the period found in step 1. The process outside OBS on the same clock is the trigger.
  3. perf with `task-clock:u,instructions:u` on one copying thread: the same instructions at twice the CPU time means memory bandwidth, not more work.
