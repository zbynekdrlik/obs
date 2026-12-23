---
paths:
  - "vendor/distroav/src/ndi-output.cpp"
  - "vendor/distroav/src/main-output.cpp"
  - "vendor/distroav/src/plugin-main.cpp"
  - "vendor/distroav/src/ndi-filter.cpp"
  - "vendor/distroav/src/ndi-sender-port.*"
  - "tests/vendored/tests/distroav_pgm_first_port_1185.rs"
  - "tests/vendored/tests/distroav_sender_port_linger_1363.rs"
  - "tests/vendored/tests/aux_sender_teardown_ordering_877.rs"
---

# DistroAV NDI senders (ports, creation, teardown)

## The program must get TCP 5961

- libndi gives ports from 5961 up in the order senders are created, and viewers cache the port. When the program lands on another one, a viewer shows a different sender's picture under the program's name.
- The scene collection's NDI filters create their senders before the program output starts. So `obs_module_post_load` reserves the program's sender (`ndi_output_reserve_main_sender`), and `ndi_output_start` adopts it (`ndi_output_take_reserved_sender`) only when name AND groups match exactly (camera-box#1185, `distroav_pgm_first_port_1185.rs`).
- The reservation is made once, at load. libndi's counter never goes back to a port, so a sender created again later cannot regain 5961; only a restart of OBS does. A program renamed in the settings loses it for that session.
- An unused reservation must be released in the module unload BEFORE `ndiLib->destroy()`, and when the main output is off.
- `ndi_output_stop` works only on a STARTED output. Every failure inside `ndi_output_start` after the sender exists therefore destroys the sender itself, or it stays announced with no picture.
- UNVERIFIED: how each viewer treats the reserved sender while it is announced and sends nothing yet.

## The port over a restart (Linux)

- libndi binds without `SO_REUSEADDR`, so one connection left in TIME_WAIT on 5961 moves the next OBS's program to 5962 for the whole session (camera-box#1363). Windows does not have this.
- Every create goes through `ndi_sender_create_tracked`, and every destroy is preceded by `ndi_sender_abort_connections_before_destroy`. A direct `send_create` / `send_destroy` brings the bug back for that sender, and its port can be the one the next program needs. `ndi-sender-port.h` explains why linger alone is not enough; `distroav_sender_port_linger_1363.rs` guards it.
- A crash or kill skips the abort, so TIME_WAIT (60 s) remains. The reserve logs `WARN-1363` and goes on. Never wait there: it blocks the start of OBS. `WARN-1363` is only for that line; the others are `PORTID-1363` and `LINGER-1363`.
- A receiver in the same process also opens listeners, from 6960 up. That is why the port search looks only at [5961, 6960).
- To reproduce, a viewer on ANOTHER machine must be receiving video when OBS stops; a local or idle one leaves no TIME_WAIT. Use a private NDI group so that nobody's viewer picks up the test sender.

## The filter senders

- A disabled filter gets no `video_render` and no destroy: its sender stays announced and frozen on the last frame. To stop a sender, remove the filter or change its settings; hiding it is not enough.
- Teardown order is pinned by `aux_sender_teardown_ordering_877.rs`: the frame pool and the worker stop before the sender goes, or the SDK reads freed memory (camera-box#877).
- The main output sends video asynchronously, and the SDK can block that call while another sender of the process is created or destroyed. So create and destroy filter senders rarely; never per scene switch.
- `ndi_filter_asyncaudio` is not under any render budget. Skipping it with the video would cut the sound, not save render time.
