---
paths:
  - "vendor/obs-studio/frontend/obs-main.cpp"
  - "vendor/obs-studio/frontend/utility/cb-log-stdout.hpp"
  - "tests/vendored/tests/frontend_log_stdout_115.rs"
---

# Frontend log and the console (obs#115)

- On Linux release builds `do_log` (obs-main.cpp) hands each line at or below LOG_INFO (and every line with --verbose) to libobs's `def_log_handler`, then writes the log file. That handler sends INFO/WARNING/DEBUG to stdout and ERROR to stderr. A launcher that keeps stdout therefore holds a full copy of the log.
- Lines that reach the console only:
  - every line before `create_log_file` opens the file (do_log is installed only after a successful open);
  - the whole log when the open fails; libobs's default handler then prints every level, DEBUG too;
  - `printf` from plugins and SDKs.
- `--quiet-stdout-after-log-open` (off by default, since v0.4.67): once the file is open, only ERROR lines still go to `def_log_handler`, which sends them to stderr.
  - `LogString` checks `logFile.good()` after each `endl`. A failed write clears `cb_log_stdout::file_ok`, copies that line and every later one again, and prints one stderr notice.
  - The start line `stdout: --quiet-stdout-after-log-open: ...` is written to the file and, once, to stdout.
  - The switch is a no-op on Windows and in _DEBUG builds.
- `frontend_log_stdout_115.rs` lifts `CurrentTimeString` / `LogString` / `LogStringChunk` / `sum_chars` / `too_many_repeated_entries` / `do_log` / `create_log_file` and libobs's `def_log_handler` verbatim into a C++ harness, with stubbed Qt and path helpers.
  - A new call in a lifted function needs a stub there.
  - A missing `obs-studio/logs` dir makes the open fail. A stream reopened on `/dev/full` gives a real write error.
  - Each run gets its own temp dir, because the tests run in parallel and a shared dir races.
