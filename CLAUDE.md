# obs

The forked OBS. Start with `docs/HANDOVER.md`.

## Playbook router

- dante-input (FFI, soak, ci) → `.claude/rules/dante-input.md` (auto-loads on its `paths:`)
- release / workflows / VERSION → `.claude/rules/release.md`
- obs-websocket graphics → `.claude/rules/obs-websocket.md`
- vlc-video (vendored) → `.claude/rules/vlc-video.md`
- JPEG XS / the vstack pin → `.claude/rules/jxs-vstack.md`
- libobs audio mixer (obs-audio.c lifts, mix exclusions) → `.claude/rules/libobs-audio.md`
- A/V-sync dock (LOCK-CORRECT, text anchors) → `.claude/rules/av-sync-dock.md`
- libobs stall probe (render/receive stall lines) → `.claude/rules/libobs-stall-probe.md`
- frontend log / console copy (do_log, --quiet-stdout-after-log-open) → `.claude/rules/frontend-log.md`
- DistroAV GPU readback (NDI preview / filter stagesurface ring) → `.claude/rules/distroav-readback.md`
- display gate (render_display budget / fps floor, every display) → `.claude/rules/mv-gate.md`
- obs-rig (rig-service contract v2, OBS on/off, machine) → `.claude/rules/obs-rig.md`
- async frame upload slots (cache_video, persistent GL buffers, obs#171) → `.claude/rules/async-slots.md`
