---
paths:
  - "vendor/obs-studio/frontend/**"
  - "tests/vendored/tests/frontend_obs_data_json_null_guard_1106.rs"
  - "tests/vendored/tests/obs_titlebar_*.rs"
  - "tests/vendored/tests/obs_projector_*.rs"
  - "tests/vendored/tests/obs_display_resize_*.rs"
  - "tests/vendored/tests/obs_crash_handler_*.rs"
---

# OBS frontend (vendored)

## Crashes

- `obs_data_get_json()` returns NULL for a NULL object and when jansson runs out of memory, and `std::string(NULL)` crashes. Use `OBSDataGetJsonSafe` (`utility/obs-data-json-safe.hpp`, camera-box#1106).
  - The conversion is often invisible: a `const std::string &` parameter such as `undo_stack::add_action` takes a `const char *`.
  - A string that is not UTF-8 does not cause it: `set_json_string` drops that key and the rest is written.
  - `obs_data_get_last_json()` returns the same NULL. `frontend_obs_data_json_null_guard_1106.rs` counts only the direct calls, so a value passed through a variable or through `obs_data_get_last_json` is not caught.
  - In a Windows crash log this class is an exception in `ucrtbase` with `Arg0=0`.
- `main_crash_handler` (`obs-main.cpp`) opens no window: a dialog kept the dead OBS on air until someone clicked (camera-box#1378). Keep the `error_code` form of the filesystem calls, because an exception out of the handler ends in `abort()` and a second dialog. It may run while another thread holds the log lock, so add no locks and no logging paths. `obs_crash_handler_no_modal_1378.rs` pins it.
- After an unclean shutdown OBS picks the normal start by itself, never the safe-mode question (camera-box#1195, `OBSApp.cpp`). `obs_unclean_shutdown_auto_normal_1195.rs` and a pwsh step in both Windows workflows check it.

## Windows on the screen

- The projector is the stock top-level window on every OS (camera-box#1357, `obs_projector_stock_toplevel_1357.rs`). Do not put the display into a child window: `setWindowFlags` recreates the native window and the GL child dies with it. Tearing or a bad present is solved in the display stack, not in the widget.
- `OBSQTDisplay` waits 150 ms before it resizes the swap chain (camera-box#1358): a resize per mouse move stalls the graphics thread for every output.
  - The first resize after creation is immediate on purpose (`resizeImmediate`); a delayed one shows a wrong-sized picture.
  - The timer is created before `WA_NativeWindow` is set, because setting it can already deliver a resize.
  - `obs_display_resize_debounce_1358.rs` counts `obs_display_resize(` in the file, comments included.
- Vsync belongs to the one full-screen program projector. The code arms it on EVERY full-screen projector that is not a multiview, so open only one of those. `OBSProjector.cpp` sets it again at every change between windowed and full screen (camera-box#1107). Each vsynced present blocks the graphics thread until the vertical blank, so a second one per tick halves the frame rate.

## Build identity in the title

- The title shows the SHA from `GENLOCK_BUILD_SHA.txt` (`widgets/NewlevelBuildSha.hpp`): next to the exe, on Linux then `/opt/obs-genlock`. Never from the current directory, where another build's file may lie.
- So it names the marker FILE. A copied exe without its marker shows the old SHA; to prove which binary runs, compare hashes.
- Do not use `__DATE__`: the Windows build is reproducible (`/Brepro`) and the value is not a date. The reader must not throw, because it runs while the main window is built.

## Adding and checking code

- A new widget file goes into `cmake/ui-widgets.cmake`. Put logic worth a test into its own C++ file without Qt widgets, like `widgets/GenlockRecentEvents.cpp`; a test can then compile it.
- Type-check one file without a build. Checked on dev1 with `OBSBasic_Scenes.cpp`, `OBSProjector.cpp`, `OBSQTDisplay.cpp` and `OBSBasicProperties.cpp`. Make a stub folder with:
  - `ui_<name>.h` for every `forms/*.ui` and `forms/source-toolbar/*.ui`, by `/usr/lib/qt6/libexec/uic`;
  - an empty `moc_<file>.cpp`;
  - `ui-config.h` from `cmake/templates/ui-config.h.in`, hashes as `0x0`;
  - the `obsconfig.h` stub of `libobs-genlock.md`.
  Then `g++ -fsyntax-only -std=c++17 -fPIC -include QtGui/QScreen -DHAVE_OBSCONFIG_H -I <stub>`, with `-I` for `libobs`, `frontend`, `frontend/api`, every `shared/*/`, `shared/qt/*/` and `shared/qt/*/include/`, and the Qt6 header folders. Leave `ENABLE_WAYLAND` undefined. It does not see moc errors (a slot without `Q_OBJECT`).
