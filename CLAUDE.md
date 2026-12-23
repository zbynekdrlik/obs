# obs

The forked OBS. Start with `docs/HANDOVER.md`.

## Playbook router

- dante-input (FFI, soak, ci) → `.claude/rules/dante-input.md` (auto-loads on its `paths:`)
- release / workflows / VERSION → `.claude/rules/release.md`
- obs-websocket graphics → `.claude/rules/obs-websocket.md`
- vlc-video (vendored) → `.claude/rules/vlc-video.md`
- JPEG XS / the vstack pin → `.claude/rules/jxs-vstack.md`
- libobs audio mixer (obs-audio.c lifts, mix exclusions) → `.claude/rules/libobs-audio.md`
- libobs genlock (obs-source.c FIFO / audio placement, how to test vendored C) → `.claude/rules/libobs-genlock.md`
- A/V-sync dock (LOCK-CORRECT, text anchors, threads) → `.claude/rules/av-sync-dock.md`
- libobs stall probe (render/receive stall lines) → `.claude/rules/libobs-stall-probe.md`; async frame upload slots (obs#171) → `.claude/rules/async-slots.md`
- frontend log / console copy (do_log, --quiet-stdout-after-log-open) → `.claude/rules/frontend-log.md`
- DistroAV GPU readback (NDI preview / filter stagesurface ring) → `.claude/rules/distroav-readback.md`
- DistroAV senders (port 5961, create / destroy) → `.claude/rules/distroav-sender.md`
- OBS frontend (crash classes, projector, title, type-check) → `.claude/rules/obs-frontend.md`
- Windows media clock (os_gettime_ns, stamps from other clocks) → `.claude/rules/windows-media-clock.md`
- display gate (render_display budget / fps floor, vsync, every display) → `.claude/rules/mv-gate.md`
- obs-rig (rig-service contract v2, OBS on/off, machine) → `.claude/rules/obs-rig.md`
