---
paths:
  - "vendor/av-sync-dock/**"
  - "tests/vendored/tests/av_sync_dock_*.rs"
  - "tests/vendored/tests/support/av_sync_dock_output.rs"
  - "tests/av-sync-measure-hold/**"
  - "tests/c/av_sync_dock_demod_bench_1381.cpp"
  - "tests/c/measure_share_lift_1470_harness.cpp"
---

# A/V-sync dock (vendored)

- The LOCK-CORRECT lock source is the first of `camerabox::CB_DOCK_LOCK_SOURCE_NAMES` (camera-box-audio.hpp: "JXS PGM src", "NDI 2ME PGM") that exists and is `obs_source_active`, i.e. shown in the program (obs#108).
  - `cb_lock_source_get()` resolves it for the read on the audio decode worker and again for the queued UI-thread write.
  - The write carries the read's index and skips when the program shows another source.
  - A switch drops `cb_offset_cluster` and skips that marker.
  - A pass with no source shown keeps `cb_lock_source_idx`.
  - A new program feed name goes into that list, never into one fixed name.
- The dock's C++ is anchored as TEXT in two places. Change a call or a log line in both:
  - the Rust twins `tests/vendored/tests/av_sync_dock_*.rs`, which read the union through `support/av_sync_dock_output.rs`;
  - the pwsh steps of BOTH `.github/workflows/windows-genlock.yml` and `windows-genlock-fast.yml`. For example, the Write case must contain exactly one `cb_apply_lock_latency_ms(act.new_delay_ms, lock_idx);`.
- A text anchor on a format string: C++ splits long ones over adjacent literals (`"... %d " "-> %dms"`). Match on `squish(src).replace("\" \"", "")`, not on the raw text (obs#108 RED had to be fixed for this).
- The glue builds only against the OBS SDK in linux-genlock.yml. Check it locally first:
  - command: `g++ -std=gnu++17 -fsyntax-only -Wall -Wextra -Werror -I vendor/obs-studio/libobs -I vendor/obs-studio/build_ubuntu/{config,libobs} -I vendor/obs-studio/frontend/api -I vendor/av-sync-dock/src -I vendor/av-sync-dock/deps/quirc/lib vendor/av-sync-dock/src/sync-test-output-audio.cpp`
  - it needs `plugin-macros.generated.h` on the include path, made from `src/plugin-macros.h.in` (it defines `OUTPUT_ID`). `build_ubuntu` is a gitignored build tree, so a fresh worktree has none;
  - test pure logic in `camera-box-audio.hpp` with a compiled C++ harness, like `av_sync_dock_lock_source_108.rs`.
- Changing a dock log line is a camera-box interface change: its av-step watchdog reads the SUGGESTED lines. Keep the existing tokens first, append new ones, and name the change in the hand-off.

## The four output files

- `sync-test-output.cpp`, `-video.cpp`, `-audio.cpp` and `-measure.cpp` are one unit split up, in the namespace `av_sync_output`; `sync-test-output-internal.hpp` declares what crosses them.
  - The declarations there leave their parameters UNNAMED: a named one repeats the definition's signature text, and an anchor's signature must occur exactly once.
  - The Rust twins read the union without comments. The pwsh side (`vendor/av-sync-dock/test/dock-output-source.ps1`, `Get-DockOutputSource` / `Get-DockBody`) keeps comments. So put no comment inside an anchored span, and do not write a banned call with its `(` in one. `av_sync_dock_output_sources_1386.rs` guards the split.
  - `-audio.cpp` is over 1000 lines. The next addition first moves the upstream demodulator out.

## Threads

- `raw_video` / `raw_audio` run on libobs's output threads and only copy a bounded block (camera-box#1367, camera-box#1381). Decoding there held up every other output.
  - Video goes through `CbDecodeMailbox` (the latest frame wins), audio through `CbAudioBlockFifo` (the newest block is dropped when full).
  - A dropped audio block marks the next one `CB_AUDIO_GAP_DROPPED`, and the worker resets its decoders: audio that is not contiguous decodes to a wrong marker.
  - `video_frames` on the diag line counts PROCESSED frames. Delivered = that + `decode_dropped`.
  - `publish_max_us=` and `audio_publish_max_us=` are the cost on the libobs thread; read them first when an output thread stalls.
- The workers `avsync-decode` and `avsync-audio` stay at NORMAL priority. A Windows `std::mutex` has no priority inheritance, so a lowered worker holding the lock would block the libobs thread.
- The libobs threads must not touch new memory: a first touch is a page fault under their lock.
  - Size and WRITE the buffers on the starting thread: `assign()`, not `reserve()` or `resize()` without a write; `prepare_slots` for the mailbox.
  - The checks count page faults (`test/cb-thread-faults.hpp`), not time. `CB_THREAD_FAULTS_EXACT` is 0 under sanitizers.
  - A fault test needs a plane of several pages, a warm-up publish and objects that stay alive, and it runs first in `main`; otherwise the allocator hands back memory that is already mapped and the test passes on broken code.
  - `st_cb_top_band_rows` is the only place that computes the copied row count. The size, the copy and the decode all take it from there.
- The source lookup by name runs on the video worker, never on an audio thread. The reference it holds is dropped on the global "source_remove" signal (`camera-box-measure-hold.hpp`, camera-box#1495, `tests/av-sync-measure-hold`); without that a removed source is never destroyed.
- The audio callback reads the mode and the phone parameters inside ONE lock section, or a mode change can pair the new mode with the old parameters.
- Do not include `camera-box-audio-worker.hpp` in the Qt file `sync-test-dock.cpp`: its `std::min` collides with the Windows `min` macro there.
- ThreadSanitizer on dev1 needs `setarch -R <test>`, because of the kernel's address randomisation.

## What the dock may measure

- It measures only when the source `mbc` (`CAMERA_BOX_MEASURE_SOURCE_NAME`) exists and a marker QR was seen within `CAMERA_BOX_TEST_SIGNAL_FRESH_NS`. The dock locks on the stream box; on strih "`mbc` not found" is normal.
- It takes that source's SHARE of the program mix, per mix tick, from `obs_add_raw_audio_callback` (camera-box#1470).
  - A source capture callback is wrong: its stamps come before the sync offset and the placement.
  - The output's own `raw_audio` is wrong too: its blocks are cut differently from the mix ticks.
  - A source with an `audio_render` (a scene, a transition) is never taken.
- `cb_video_qr_record` first drops the QR of a reserved origin (`CAMERA_BOX_RESERVED_ORIGIN_RUN_IDS`, camera-box#1404): a test pattern from another generator otherwise pairs with the rig's audio.
- A cluster with `mad` near 0 means a second DIGITAL emitter of the marker reaches the mix; a real camera and microphone path always scatters (camera-box#1470).
- Staleness follows the advance of the input COUNTERS (`CbDockInputStaleness`), not of decoded markers (camera-box#1177). Silence with a live input is normal.
- `CbDockPairingWatchdog` resets the pairing when preambles keep coming and nothing pairs. In its `PAIRING-RECOVER` line `crc_ok` near 1/256 of the preambles is chance level: the waveform is bad upstream, and no reset here helps (camera-box#1153).

## The lock corrector

- The Rust authority is `vstack:vcapture/src/av_sync_dock.rs`; `camera-box-audio.hpp` is its port. `av_sync_dock_cpp_mirror_gate.rs` runs `test/camera-box-selftest.cpp`, whose expected values were copied by hand. A change to the arithmetic goes into all three.
- The hold band is `[margin, 2 * margin)` and a correction aims at `1.5 * margin`. The upper edge is EXCLUSIVE on purpose: an inclusive edge was tried and reverted. `av_sync_dock_lock_926.rs` pins it.
- `CB_DOCK_LOCK_DISPLAY_ADDITIVE_MS` stays 0 (static_assert, camera-box#1004): the display's residual is not stable, so a constant would add an error on some days. A tool that reads the offset adds its own.
- Do not retune `CB_CLUSTER_TOL_MS`, `CB_CLUSTER_MIN_MATCHED`, `CB_CLUSTER_MAX_MAD_MS` or `CB_CLUSTER_HOLD_MULTIPLIER` from an offline analysis of a recording. It measures another path with another scatter (camera-box#735).
- The corrector only SUGGESTS by default. A test that an actuator is off must check both that the value stays and that the SUGGESTED line still appears; the first alone also passes when the dock is dead.
