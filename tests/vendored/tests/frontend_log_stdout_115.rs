//! obs#115 (camera-box#1553): `--quiet-stdout-after-log-open`.
//!
//! On Linux release builds the frontend's `do_log` copies every line at or below LOG_INFO to
//! libobs's default handler (stdout; ERROR to stderr). On strih-pp the launcher's stdout file reached
//! 680 MB. With the switch, once the log file is open and writing, only ERROR lines still reach the
//! default handler; the switch is off by default.
//!
//! The frontend's real logging code is lifted VERBATIM from `frontend/obs-main.cpp` (`CurrentTimeString`,
//! `LogString`, `LogStringChunk`, `sum_chars`, `too_many_repeated_entries`, `do_log`,
//! `create_log_file`) with libobs's real `def_log_handler` (util/base.c), into a C++ harness with
//! stubbed Qt / path helpers, compiled with -Werror. Each case runs the harness in its own process
//! and reads its stdout, stderr and the log file:
//!
//! - off: today's behaviour (INFO/WARNING on stdout, ERROR on stderr, all in the file);
//! - on: lines before the open stay on stdout; after it INFO/WARNING are in the file only, ERROR on
//!   stderr; the start line names the switch on stdout and in the file; the file is otherwise the
//!   same as with the switch off;
//! - on, the log file cannot be opened: everything stays on stdout/stderr;
//! - on, a later write error (the log stream reopened on /dev/full): that line and every later one
//!   are copied to stdout again, and stderr says so once.
//!
//! A C++ compiler is required: the gate fails loudly without one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const MAIN: &str = "vendor/obs-studio/frontend/obs-main.cpp";
const BASE_C: &str = "vendor/obs-studio/libobs/util/base.c";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("obs#115: read {rel}: {e}"))
}

/// A function, by its signature, through its first top-level closing brace.
fn lift_fn(src: &str, signature: &str) -> String {
    assert_eq!(
        src.matches(signature).count(),
        1,
        "obs#115: `{signature}` must appear exactly once"
    );
    let a = src.find(signature).unwrap();
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#115: `{signature}` does not end"));
    src[a..a + b + 3].to_string()
}

/// The `#define NAME ...` lines of `names`, verbatim.
fn defines(src: &str, names: &[&str]) -> String {
    names
        .iter()
        .map(|n| {
            src.lines()
                .find(|l| l.starts_with(&format!("#define {n} ")))
                .unwrap_or_else(|| panic!("obs#115: no #define {n}"))
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

const PRELUDE: &str = r#"
#include <atomic>
#include <chrono>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fstream>
#include <mutex>
#include <ratio>
#include <sstream>
#include <string>
#include <utility/cb-log-stdout.hpp>

#define LOG_ERROR 100
#define LOG_WARNING 200
#define LOG_INFO 300
#define LOG_DEBUG 400
#define UNUSED_PARAMETER(p) ((void)(p))

using namespace std;

typedef void (*log_handler_t)(int lvl, const char *msg, va_list args, void *p);
static log_handler_t def_log_handler;
static bool log_verbose = false;
static bool unfiltered_log = false;
string currentLogFile;
string lastLogFile;

/* Qt stubs: LogString posts each line to the log viewer */
struct QString {
	explicit QString(const char *) {}
};
namespace Qt {
enum ConnectionType { QueuedConnection };
}
#define Q_ARG(type, value) 0
struct QMetaObject {
	template<typename... A> static bool invokeMethod(A...) { return true; }
};
static void *App() { return nullptr; }

/* libobs stubs: the current handler, as util/base.c keeps it */
static log_handler_t cur_handler;
static void *cur_param;
static void base_set_log_handler(log_handler_t h, void *p)
{
	cur_handler = h;
	cur_param = p;
}
static void blog(int level, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
static void blog(int level, const char *fmt, ...)
{
	va_list a;
	va_start(a, fmt);
	cur_handler(level, fmt, a, cur_param);
	va_end(a);
}

/* path helpers create_log_file calls */
static string g_dir;
template<typename T> struct BPtr {
	T *p;
	BPtr(T *x) : p(x) {}
	~BPtr() { free(p); }
	operator T *() const { return p; }
	T *Get() const { return p; }
};
static char *GetAppConfigPathPtr(const char *name)
{
	return strdup((g_dir + "/" + name).c_str());
}
static void get_last_log(bool, const char *, string &) {}
static void delete_oldest_file(bool, const char *) {}
static string GenerateTimeDateFilename(const char *ext)
{
	return string("test.") + ext;
}

@LIBOBS_DEF@
@CURRENT_TIME@
@LOG_STRING@
@LOG_CHUNK@
@REPEAT_DEFS@
@SUM_CHARS@
@REPEATED@
@DO_LOG@
@CREATE@

static fstream logFile;

int main(int argc, char **argv)
{
	if (argc != 3)
		return 2;
	const string mode = argv[1];
	g_dir = argv[2];
	def_log_handler = libobs_def_log_handler;
	base_set_log_handler(libobs_def_log_handler, nullptr);
	if (mode != "off")
		cb_log_stdout::quiet_after_open.store(true);
	if (mode == "verbose")
		log_verbose = true;

	blog(LOG_INFO, "line before the open");
	blog(LOG_ERROR, "error before the open");
	create_log_file(logFile);
	blog(LOG_INFO, "info after the open");
	blog(LOG_WARNING, "warning after the open");
	blog(LOG_ERROR, "error after the open");
	blog(LOG_DEBUG, "debug after the open");
	if (mode == "repeat") {
		/* 35 of one ERROR: the file's repeat filter keeps 31, stderr gets all */
		for (int i = 0; i < 35; i++)
			blog(LOG_ERROR, "repeated error");
		blog(LOG_INFO, "info after the repeats");
	}
	if (mode == "write-error") {
		/* a later write error: the stream now writes to /dev/full (ENOSPC on endl's flush) */
		logFile.close();
		logFile.open("/dev/full", ios_base::out);
		blog(LOG_INFO, "info after the write error 1");
		blog(LOG_INFO, "info after the write error 2");
		blog(LOG_WARNING, "warning after the write error");
	}
	fflush(stdout);
	fflush(stderr);
	return 0;
}
"#;

struct Out {
    stdout: String,
    stderr: String,
    file: Option<String>,
}

fn harness_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let main = read(MAIN);
        let base = read(BASE_C);
        let def = lift_fn(
            &base,
            "static void def_log_handler(int log_level, const char *format, va_list args, void *param)\n{",
        )
        .replace("static void def_log_handler(", "static void libobs_def_log_handler(");
        let src = PRELUDE
            .replace("@LIBOBS_DEF@", &def)
            .replace("@CURRENT_TIME@", &lift_fn(&main, "string CurrentTimeString()\n{"))
            .replace(
                "@LOG_STRING@",
                &lift_fn(&main, "static void LogString(fstream &logFile, const char *timeString, char *str, int log_level)\n{"),
            )
            .replace(
                "@LOG_CHUNK@",
                &lift_fn(&main, "static inline void LogStringChunk(fstream &logFile, char *str, int log_level)\n{"),
            )
            .replace("@REPEAT_DEFS@", &defines(&main, &["MAX_REPEATED_LINES", "MAX_CHAR_VARIATION"]))
            .replace("@SUM_CHARS@", &lift_fn(&main, "static inline int sum_chars(const char *str)\n{"))
            .replace(
                "@REPEATED@",
                &lift_fn(
                    &main,
                    "static inline bool too_many_repeated_entries(fstream &logFile, const char *msg, const char *output_str)\n{",
                ),
            )
            .replace(
                "@DO_LOG@",
                &lift_fn(&main, "static void do_log(int log_level, const char *msg, va_list args, void *param)\n{"),
            )
            .replace("@CREATE@", &lift_fn(&main, "static void create_log_file(fstream &logFile)\n{"));
        let dir = std::env::temp_dir().join(format!("frontend-log-stdout-115-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("obs#115: scratch dir");
        let c = dir.join("harness.cpp");
        let bin = dir.join("harness");
        fs::write(&c, src).expect("obs#115: write harness");
        let inc = repo().join("vendor/obs-studio/frontend");
        let out = Command::new("c++")
            .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-Wno-unused-function"])
            // the Qt stub's Q_ARG drops LogString's log_level
            .arg("-Wno-unused-parameter")
            .arg("-I")
            .arg(&inc)
            .arg(&c)
            .arg("-o")
            .arg(&bin)
            .output()
            .expect("obs#115: a C++ compiler (c++) is required -- this gate never skips");
        assert!(
            out.status.success(),
            "obs#115: the harness does not compile:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        bin
    })
}

fn run(mode: &str, logs_dir_writable: bool) -> Out {
    // one dir per call: the tests run in parallel
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "frontend-log-stdout-115-{}-{mode}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    if logs_dir_writable {
        fs::create_dir_all(dir.join("obs-studio/logs")).unwrap();
    }
    // without obs-studio/logs the open fails (as an unwritable or missing logs dir does)
    let out = Command::new(harness_bin())
        .arg(mode)
        .arg(&dir)
        .output()
        .expect("obs#115: run the harness");
    assert!(out.status.success(), "obs#115: harness {mode} failed");
    let file = fs::read_to_string(dir.join("obs-studio/logs/test.txt")).ok();
    let _ = fs::remove_dir_all(&dir);
    Out {
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        file,
    }
}

/// The file's lines without the "HH:MM:SS.mmm: " time prefix.
fn file_lines(file: &str) -> Vec<String> {
    file.lines()
        .map(|l| l.split_once(": ").map_or(l, |(_, rest)| rest).to_string())
        .collect()
}

const START_LINE: &str = "stdout: --quiet-stdout-after-log-open: INFO/WARNING lines go to the log file only from here; ERROR lines still go to stderr";

#[test]
fn off_by_default_every_line_is_on_the_console_and_in_the_file_115() {
    let o = run("off", true);
    assert_eq!(
        o.stdout,
        "info: line before the open\ninfo: info after the open\nwarning: warning after the open\n"
    );
    assert_eq!(
        o.stderr,
        "error: error before the open\nerror: error after the open\n"
    );
    assert_eq!(
        file_lines(o.file.as_deref().expect("obs#115: the log file")),
        [
            "info after the open",
            "warning after the open",
            "error after the open"
        ]
    );
}

#[test]
fn on_info_and_warning_stay_in_the_file_errors_on_stderr_115() {
    let o = run("on", true);
    // before the open: the default handler, as without the switch; after it only the start line
    assert_eq!(
        o.stdout,
        format!("info: line before the open\ninfo: {START_LINE}\n")
    );
    assert_eq!(
        o.stderr,
        "error: error before the open\nerror: error after the open\n"
    );
    let on = file_lines(o.file.as_deref().expect("obs#115: the log file"));
    assert_eq!(on[0], START_LINE);
    // the file is otherwise exactly as with the switch off
    let off = file_lines(run("off", true).file.as_deref().unwrap());
    assert_eq!(on[1..], off[..]);
}

#[test]
fn on_a_log_file_that_cannot_open_keeps_everything_on_the_console_115() {
    let o = run("on", false);
    assert!(o.file.is_none());
    // libobs's default handler stays: every level, DEBUG too, as before the frontend took over
    assert_eq!(
        o.stdout,
        "info: line before the open\ninfo: info after the open\nwarning: warning after the open\n\
         debug: debug after the open\n"
    );
    assert_eq!(
        o.stderr,
        "error: error before the open\nerror: Failed to open log file\nerror: error after the open\n"
    );
}

#[test]
fn on_a_later_write_error_puts_the_log_back_on_stdout_115() {
    let o = run("write-error", true);
    assert_eq!(
        o.stdout,
        format!(
            "info: line before the open\ninfo: {START_LINE}\ninfo: info after the write error 1\n\
             info: info after the write error 2\nwarning: warning after the write error\n"
        )
    );
    assert_eq!(
        o.stderr,
        "error: error before the open\nerror: error after the open\n\
         error: log file write failed: copying the log to stdout again (--quiet-stdout-after-log-open, obs#115)\n"
    );
    // what was written before the error is in the file
    let lines = file_lines(o.file.as_deref().unwrap());
    assert_eq!(
        lines,
        [
            START_LINE,
            "info after the open",
            "warning after the open",
            "error after the open"
        ]
    );
}

#[test]
fn on_a_repeated_error_burst_reaches_stderr_whole_while_the_file_filters_it_115() {
    let o = run("repeat", true);
    assert_eq!(o.stderr.matches("error: repeated error\n").count(), 35);
    assert!(!o.stdout.contains("info after the repeats"));
    let lines = file_lines(o.file.as_deref().unwrap());
    // MAX_REPEATED_LINES 30: the first + 30 repeats, then the summary when the next line differs
    assert_eq!(lines.iter().filter(|l| *l == "repeated error").count(), 31);
    assert!(lines.contains(&"Last log entry repeated for 4 more lines".to_string()));
    assert_eq!(lines.last().unwrap(), "info after the repeats");
}

#[test]
fn on_with_verbose_debug_lines_stay_in_the_file_115() {
    let o = run("verbose", true);
    assert_eq!(
        o.stdout,
        format!("info: line before the open\ninfo: {START_LINE}\n")
    );
    let lines = file_lines(o.file.as_deref().unwrap());
    assert!(lines.contains(&"debug after the open".to_string()));
}

/// The switch is parsed as a command-line argument and documented in --help; it is off unless given.
#[test]
fn the_switch_is_an_argument_off_by_default_115() {
    let main = read(MAIN);
    assert!(main.contains(
        "} else if (arg_is(argv[i], \"--quiet-stdout-after-log-open\", nullptr)) {\n\t\t\tcb_log_stdout::quiet_after_open.store(true);"
    ));
    assert!(main.contains("\"--quiet-stdout-after-log-open: "));
    let hdr = read("vendor/obs-studio/frontend/utility/cb-log-stdout.hpp");
    assert!(hdr.contains("inline std::atomic<bool> quiet_after_open{false};"));
    assert!(
        Path::new(&repo().join("vendor/obs-studio/frontend/utility/cb-log-stdout.hpp")).exists()
    );
}
