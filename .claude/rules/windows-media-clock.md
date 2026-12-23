---
paths:
  - "vendor/obs-studio/libobs/util/platform-windows.c"
  - "vendor/obs-studio/libobs/util/windows/qpc-timestamp.h"
  - "vendor/obs-studio/libobs/util/platform.h"
  - "vendor/obs-studio/plugins/win-wasapi/win-wasapi.cpp"
  - "vendor/obs-studio/plugins/win-dshow/**"
  - "vendor/obs-studio/plugins/obs-browser/browser-client.cpp"
  - "vendor/obs-studio/plugins/vlc-video/vlc-video-source.c"
  - "vendor/obs-studio/frontend/widgets/GenlockLockState.hpp"
---

# The disciplined Windows media clock (camera-box#1372)

- `os_gettime_ns()` on Windows integrates QPC at the RATE dantesync sets for the system time, not at raw QPC. Otherwise OBS drifts against senders that follow the fleet time.
- It follows the rate and never a STEP of the date; never "fix" it to follow steps. libobs needs a monotonic clock, and a date step is handled where stamps are placed (`libobs-genlock.md`).
- It is not the Dante grandmaster's clock. A Dante source still needs its own resampling.
- `GetSystemTimeAdjustmentPrecise` counts in QPC units, and a LARGER adjustment makes the time run slower against the formula one expects: the rate is increment / adjustment. A swapped sign looks right at 0 ppm and doubles the error elsewhere.
- Readers take a sequence counter, not an SRW lock. A waiting SRW writer blocks new readers, so the poll would stall every thread that asks for the time.
- `os_sleepto_ns()` waits on the same clock. A new wait or deadline computed from raw QPC drifts away from the frame grid.

## Stamps from other clocks

- A device or library stamp on raw QPC is mapped by its AGE: read that clock's "now" next to the stamp and subtract the age from `os_gettime_ns()` (`os_foreign_clock_map_ns` in `qpc-timestamp.h`). Used by WASAPI, obs-browser and vlc-video. A new source that passes such a stamp on needs it too; a direct stamp drifts tens of milliseconds an hour and then snaps.
- Take "now" from the clock the stamp was made on. A stamp over 60 s away from it passes unchanged, so the wrong clock shows no error.
- CEF's header says the audio time is since the Unix epoch. It is not: it is on the QPC-based tick clock.
- Known limit: DirectShow (win-dshow) stamps are not mapped.

## Checking and shipping

- The mapping is compiled into the plugin DLLs and the clock into `obs.dll`. Ship both from one build: an old plugin with a new `obs.dll` drifts silently, and a plugin that uses a new export does not load on an old one.
- The status-bar text mirrors the values of `os_gettime_discipline()` by hand (`genlock_media_discipline` in `GenlockLockState.hpp`). A new state goes into both.
- The Rust authority is `vstack:vcapture/src/os_clock_discipline.rs`. The test that runs the C block against it, `os_clock_discipline_parity_1372.rs`, is only in `camera-box:tests/`, although the comments in the C name it; so is `vlc_video_media_clock_1425.rs`. Here only the pwsh steps check the text. A change to the arithmetic needs a run of the lifted block.
- A threaded test for "never goes backwards" passes on broken code unless it injects stalls between the reads of the sequence.
- `browser-client.cpp` compiles only where `ENABLE_BROWSER` is on: not in `windows-genlock-fast.yml` and not in the Linux compile gate. A green fast run says nothing about it.
