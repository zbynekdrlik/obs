/*
 * obs#115 (camera-box#1553): `--quiet-stdout-after-log-open`.
 *
 * On Linux release builds the frontend's do_log hands every line at or below LOG_INFO to libobs's
 * default handler, which prints INFO/WARNING/DEBUG to stdout and ERROR to stderr (util/base.c), and
 * then writes the log file. A launcher that keeps OBS's stdout in a file thus duplicates the whole
 * log there (strih-pp 28.11.2026: strih-obs-start.log 680 MB on a tmpfs /tmp). With the switch on,
 * once the log file is open and writing, only ERROR lines still reach the default handler (stderr);
 * the log file is written exactly as before.
 *
 * Untouched by the switch (do_log never sees them, or the decision below keeps them):
 * - lines before the log file opens: create_log_file installs do_log only after a successful open,
 *   so the default handler prints them;
 * - a log file that fails to open: do_log is never installed, the default handler prints all;
 * - after a write error on the log file: file_ok is cleared and every line is copied again.
 *
 * Pure and header-only: tests/vendored/tests/frontend_log_stdout_115.rs compiles it with the lifted
 * do_log / LogString / create_log_file.
 */
#pragma once

#include <atomic>

namespace cb_log_stdout {

/* the frontend's switch (set once by the argument loop, before the log file opens) */
inline std::atomic<bool> quiet_after_open{false};
/* the log file is open and its last write succeeded */
inline std::atomic<bool> file_ok{false};
/* the one stderr notice of a failed write was printed */
inline std::atomic<bool> write_error_noted{false};

/* Whether a do_log line goes to libobs's default handler (stdout / stderr) too. `error_level` is
 * LOG_ERROR (passed in: this header does not include libobs). */
inline bool copy_to_stdout(int log_level, bool quiet, bool file_open_ok, int error_level)
{
	return !quiet || !file_open_ok || log_level <= error_level;
}

} // namespace cb_log_stdout
