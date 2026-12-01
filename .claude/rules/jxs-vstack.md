---
paths:
  - "vstack.pin"
  - "vendor/distroav/src/jxs-*"
  - "tests/vendored/tests/jxs_*.rs"
  - "tests/jxs-output-retry/**"
---

# JPEG XS / the vstack pin

- obs moves the vstack pin (vstack ships the JPEG XS crates; camera-box asks for the move). A move touches three places together:
  - `vstack.pin`: the tag and the full commit;
  - `tests/vendored/Cargo.toml`'s `rig-core` tag;
  - `cargo update -p rig-core` in tests/vendored.

  The `vstack_pin_and_rig_core_tag_agree` gate (obs#62) fails when they differ. Before pushing, run the whole vendored suite with `VSTACK_SRC` = a `git clone --depth 1 --branch <tag>` of vstack (obs#81: it caught the rig-core tag).
- Read the C ABI headers' diff (`jxs/send-ffi/include/camera_box_jxs_send.h`, `jxs/recv-ffi/include/camera_box_jxs.h`) in `gh api repos/zbynekdrlik/vstack/compare/<old>...<new>`. obs never checks the ABI version for equality; `jxs-source.cpp` only logs `cbjxs_abi_version()`. A new pace source code needs its word in `cb_jxs_out_pace_source` (`jxs-output-decide.h`), checked in tests/jxs-output-retry. Example: v0.1.12's 5 = `frame-spread`.
- A status-line field is gated by running the shipped function, not by a text match. `tests/vendored/tests/jxs_decoder_opens_86.rs` lifts `jxs_log_status` into a C++ harness with `obs_log` as a `printf` macro, so `-Wformat=2 -Werror` catches a format/argument mismatch. It compiles against the pinned header and asserts the printed window deltas.
- Verify a vstack release in the bundle: `BUNDLE_MANIFEST.json`'s `vstack_tag` / `vstack_commit`, and `strings` on `distroav.so` for a new status word.
- vstack v0.1.20 (obs#100): receiver ABI 6, `cbjxs_set_decoder_cores`. Each jxs source carries `jxs_decoder_cores` (a cpulist, "" = no call), applied by `jxs_apply_decoder_cores` right after `cbjxs_open`; a changed list reopens (`cb_jxs_reopen_needed`). A new `cb_jxs_config` field needs every aggregate initializer extended (jxs-source.cpp's default config too): `-Wmissing-field-initializers` under `-Werror` breaks the vendored compile gate otherwise. Check it locally with `g++ -std=gnu++17 -fsyntax-only -Wall -Wextra -Werror -I vendor/obs-studio/libobs -I vendor/obs-studio/build_ubuntu/{config,libobs} -I <vstack>/jxs/recv-ffi/include -I vendor/distroav/{src,lib} vendor/distroav/src/jxs-source.cpp`. `jxs_decoder_opens_86` checks ABI >= 5, not an exact version.
- DistroAV's NDI output and filter (obs#76): never pass a non-zero timeout to `send_get_no_connections` from a raw audio/video callback. The SDK waits that many ms for a connection when none arrives, and on OBS's audio thread a 10 ms wait once a second made every audio output late (stream-snv 22.11: `audio-stall #1367` out_cb_max_ms p50 10.1 'NDI Main Output', dante-input TX underruns). `tests/vendored/tests/ndi_no_connections_wait_76.rs` gates every call. The `audio-stall #1367` line's `out_cb_name` / `out_cb_max_ms` names the output that holds the audio thread.
- vstack v0.1.25 (obs#120, vstack#38): the resend reserve. Sender ABI 4 gets `cbjxs_send_config.resend_hold_ms` / `resend_cap` (jxs-output.json keys of the same names, 0 = off, clamped in `jxs-output-decide.h`). Receiver ABI 7 gets `cbjxs_set_hold_ms`: each source's `jxs_hold_ms`, applied after `cbjxs_open` and before the first `cbjxs_next_frame` (the receiver reads datagrams only there, so there is no race), and a changed hold reopens. Its `cbjxs_take_hold_stats` counters go on the report line before `decoder_opens=`.
- **Gotcha: the sender's counters are not always in `cbjxs_send_stats`.** v0.1.25's `resend_*` are only in the sender's own `jxs send: fps=` line, and `cb_jxs_out_forward_line` drops that line. The forwarder keeps those words (`cb_jxs_out_resend_words`), and `jxs_output_log_status` appends them. A new sender-only status field needs the same treatment, or a vstack ABI field. `tests/vendored/tests/jxs_output_resend_120.rs` lifts the forwarder and the status line.
- `tests/vendored/tests/jxs_decoder_cores_100.rs` text-matches the line order after `cbjxs_open` (`open_cfg = cfg; jxs_apply_decoder_cores; cbjxs_set_late_ms`). Add a new post-open call after `cbjxs_set_late_ms`.
- vstack v0.1.27 (obs#124, vstack#45): sender ABI 5 grows `cbjxs_send_config` from 32 to 40 bytes. It adds `send_slice_100us` (replaces `reserved`, offset 23), `send_fifo_prio` (offset 32) and `send_nice` (offset 33), plus `reserved[6]`. They are jxs-output.json keys of the same names, 0 = as before, clamped in `jxs-output-decide.h` to 0..255 / 0..89 / -20..19. The library fails the open outside its bounds, so the clamps keep a setting from failing the start. The config is a zeroed aggregate, so `reserved` stays 0. `tests/vendored/tests/jxs_output_sched_124.rs` static-asserts the size and offsets against the pinned header. Before you write a new offset into a test, measure it with `offsetof` on the pinned header.
- Since vstack v0.1.26 (vstack#43), an empty `jxs_cores` means the mask of the thread that calls `cbjxs_send_open`, no longer every CPU. jxs-output opens the sender from the output start or from `g_retry_thread`, and both inherit OBS's mask.
