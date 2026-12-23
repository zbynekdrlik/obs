---
paths:
  - "vendor/obs-studio/libobs/obs-source.c"
  - "vendor/obs-studio/libobs/obs-genlock-*.h"
  - "vendor/obs-studio/libobs/media-io/asrc-compensator.*"
  - "vendor/obs-studio/libobs/obs-canvas.c"
  - "vendor/obs-studio/libobs/media-io/video-io.c"
  - "tests/vendored/tests/genlock_*.rs"
  - "tests/vendored/tests/genlock_audio_ingest_lift/**"
  - "tests/vendored/tests/genlock_audio_pairing_lift/**"
  - "tests/c/genlock_audio_*"
---

# libobs genlock (obs-source.c: FIFO release, audio placement, ASRC)

## Who checks a change

- The genlock code is anchored as TEXT in the Rust tests AND in pwsh steps of `.github/workflows/windows-genlock.yml` and `windows-genlock-fast.yml`. A renamed function or log line is changed in all of them. A header comment in `genlock_audio_step_hold_wiring_1381.rs` says the workflows are retired; that is true of camera-box, not here.
- Before a push run every test that reads the file: `grep -l obs-source.c tests/vendored/tests/*.rs`. The test's name often does not tell.
- The release and pairing arithmetic has a Rust authority in vstack: `vstack:rig/core/src/genlock_backlog.rs`, `genlock_n2_grid.rs`, `genlock_audio_pairing.rs` (same folder). vstack's C-against-Rust tests (`vstack:vcapture/tests/genlock_*.rs`) read a FROZEN camera-box commit (`vstack:scripts/fetch-vcapture-vendor.sh`), not this repo. A change to mirrored C here stays green there and needs its own check here plus a vstack ticket.
- `obs-genlock-render-tick-pin.h` names a lift test `genlock_render_tick_pin_1357.rs`, which is only in `camera-box:tests/`. Here `genlock_rt_pin.rs` checks the wiring.
- Type-check the whole file without a build (2 s; one `-Wcomment` warning is upstream's):
  `gcc -std=gnu11 -fsyntax-only -Wall -Wextra -Wformat=2 -DHAVE_OBSCONFIG_H -I <stub> -I vendor/obs-studio/libobs -I vendor/obs-studio/deps -I vendor/obs-studio/deps/libcaption vendor/obs-studio/libobs/obs-source.c`.
  `<stub>` holds an `obsconfig.h` that defines `OBS_DATA_PATH`, `OBS_PLUGIN_PATH`, `OBS_PLUGIN_DESTINATION`, `OBS_RELEASE_CANDIDATE` and `OBS_BETA`.
- A static function used above its definition needs a forward declaration. gcc may only warn; MSVC fails the Windows build (C4013, then C2371). A test that looks for the definition must skip the line ending in `;`.

## Video: the FIFO and its release

- State remembered per source describes one delay line, so it is cleared wherever that line ends (camera-box#1003): at all three `free_async_cache(source);` calls, in `genlock_backward_regime_end()` and in `obs_source_set_genlock_latency_ms()` when the value changes. A field missed at one of them aims the next relock at a phase from before the flush.
- A new field's clear goes AFTER `free_async_cache(source);`. `genlock_release_cadence.rs` counts the adjacent pair `source->genlock_phase_anchor_ns = 0; free_async_cache(source);`.
- Another way to shed a frame gets its own `if` block next to the `genlock_should_converge_phase(source, reserve_ms, interval, wall_now) &&` one. The tests need that text and the erase shortly after it. All sheds share the throttle `genlock_ticks_since_drain`: two independent throttles would shed twice as fast as either limit allows.
- A change that holds frames LONGER must recompute `genlock_source_drop_cap`. Reaching the cap drops the WHOLE queue and rebuilds the delay, which is a visible jump, not one lost frame (camera-box#1367). Budget the 60 fps arrival and the burst reserve, not the average depth.
- `genlock_measure_source_multiple` takes the SMALLEST stamp delta of several queued frames (`GENLOCK_MEASURE_SCAN_DEPTH`, camera-box#1042). The first pair alone reads a lost frame as a slower source. The multiple is a stamp property; the real arrival rate is the received count over `ts_present` between two `genlock-fifo audit` lines.
- Statistics about what was shown read the presented `next_frame`. `async_frames.array[0]` read before the sheds may be a frame that is dropped.
- A field only for the audit line needs no `struct obs_genlock_stats` change. That struct is read across the DLL border: only append, and raise `OBS_GENLOCK_STATS_VERSION`.

## Audio: a wall step and the relabel

- When the date steps, sender and receiver do not step together. The step hold and the pending relabel in `source_output_audio_data` keep the sound continuous over that gap (camera-box#1381). Stock OBS would place the packet over queued audio, or drop the whole queue past 2 s.
- NDI stamps are multiples of 100 ns and a packet is not. A one-slot jump therefore reads as a packet +34 or -66 ns, hence `GENLOCK_AUDIO_RELABEL_FORWARD_TOLERANCE_NS`. A comparison with exactly one packet is right on some grid positions and wrong on others; a test must sweep the position (`StepCase.step_offset_ns` in the bench).
- A pause or restart also jumps the stamps, but its ARRIVAL has the same gap. A test scenario without the arrival gap is a relabel, not a pause, and proves the wrong branch.
- After a wrong placement the ASRC repays at most 1000 ppm, so 1 ms of error takes a second or more to go. Prefer a hold that is a little long over one that releases early.
- Known limit: a sender whose stamps follow its raw clock, and whose step packet comes late after the receiver stepped first, leaves about 7-8 ms for about 12 minutes.
- The bench for all of this is `vstack:vcapture/src/asrc_timecode_step_bench.rs` (with `asrc_timecode_bench.rs` and `asrc_timecode_pending_bench.rs`). It models the shipped C in Rust; it does not run it. The shipped bytes run in `genlock_audio_relabel_ingest_1381.rs` and `genlock_audio_arrival_rebase_1425.rs`.
- A new bench scenario states who steps first, the arrival jitter, the grid position and what the sender does (jump, burst, relabel, never). Leaving one at its default has hidden a real failure each time.

## Tests that lift the C and compile it

- Lift the shipped bytes; never retype them in the harness. Compile with `-Wall -Wextra -Wformat=2 -Werror` (pure arithmetic also `-Wconversion`).
- See the test fail before trusting it: mutate the C and run. Check that the mutation hit code and not a comment with the same words, and that it failed on a VALUE. A kill by `-Werror` (an unused variable) proves nothing; write the mutant so that it compiles.
- Include the exact tie of every comparison; `<` against `<=` survives otherwise.
- `static` state in the lifted C lives through all scenarios of one process. Reset it, or run one process per scenario.
- To check a logged VALUE, give the harness a `blog` stub with the printf format attribute that prints. An anchor on the format string does not see swapped arguments. `genlock_audio_relabel_ingest_1381.rs` does this.
- Tests in one file run in parallel: build a shared harness once behind a `OnceLock`, or two threads write the same binary.
- Name a stub struct in one place only. GCC 14 rejects the implicit pointer conversions that older versions only warned about.

## Borrowed video pointers

- An output borrows `output->video` from a mix it does not own. Every path that frees a mix clears the borrowed copies FIRST: obs-websocket lists outputs on its own thread and reads through them (camera-box#793, camera-box#1026). See `obs_canvas_clear_mix`; `outputs_mutex` is released before `mixes_mutex` is taken. `ws_enum_output_video_detach_1026.rs` pins both, `video_io_null_guard.rs` the NULL-safe getters.
