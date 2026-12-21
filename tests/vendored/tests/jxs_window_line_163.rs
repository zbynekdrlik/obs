//! obs#163 (vstack v1.9.24, vstack#124, camera-box#1637): the JPEG XS receiver C ABI 10 hands over
//! the receiver's own line of each finished 5 s window (`cbjxs_take_window_line`): stamp to first
//! datagram, first to last datagram, stamp to decoded. The jxs source logs it per input, so strih's
//! log splits the camera and the network from its own receive and decode.
//!
//! The line has its own prefix, `jxs-recv '<input>':`. It carries `fps=` and other words of the
//! `jxs-source '<input>':` status line, whose readers would otherwise count a window twice.
//!
//! The library keeps only the newest line, so the call sits after every `cbjxs_next_frame`, never
//! on the 5 s status clock.

#[path = "support/vstack.rs"]
mod vstack;

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-source.cpp";
const HEADER: &str = "jxs/recv-ffi/include/camera_box_jxs.h";

fn repo(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("obs#163: read {rel}: {e}"))
}

/// One function of `src` from `signature` to its closing `\n}\n`.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#163: `{signature}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#163: `{signature}` does not end"));
    &src[a..a + b]
}

#[test]
fn the_pinned_receiver_abi_hands_over_the_window_line() {
    let header = vstack::read(HEADER);
    let abi: u32 = header
        .split("#define CBJXS_ABI_VERSION ")
        .nth(1)
        .and_then(|rest| rest.split('u').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("obs#163: the pinned header has no CBJXS_ABI_VERSION");
    assert!(
        abi >= 10,
        "obs#163: the pinned vstack's receiver ABI is {abi}, below 10"
    );
    assert!(
        header
            .contains("size_t cbjxs_take_window_line(cbjxs_receiver *rx, char *buf, size_t len);"),
        "obs#163: the pinned header does not declare cbjxs_take_window_line"
    );
}

/// After every poll, frame or not, and before the 5 s status block. The failed-poll path closes the
/// receiver and continues, so the call never sees a closed one.
#[test]
fn the_window_line_is_taken_after_every_poll() {
    let src = repo(SOURCE);
    let body = function(&src, "static void jxs_thread(");
    let call = "\n\t\tjxs_log_window(s, rx);\n";
    assert_eq!(
        body.matches(call).count(),
        1,
        "obs#163: jxs_thread takes the window line once per loop, at the loop's own level"
    );
    let at = body.find(call).unwrap();
    let poll = body.find("cbjxs_next_frame(").expect("obs#163: no poll");
    let failed = body.find("receiver failed (").expect("obs#163: no failure");
    let status = body
        .find("if (now - last_status_ns >= CB_JXS_STATUS_PERIOD_NS)")
        .expect("obs#163: no status block");
    assert!(
        poll < failed && failed < at && at < status,
        "obs#163: the window line is taken after the poll and its failure path, before the status block"
    );
}

const HARNESS: &str = r#"
#include <cstdint>
#include <cstdio>
#include <cstring>
#include "camera_box_jxs.h"

#define LOG_INFO 300
#define obs_log(level, ...) (printf("[%d] ", (level)), printf(__VA_ARGS__), printf("\n"))

struct jxs_source {
	void *source;
};
static const char *obs_source_get_name(void *) { return "JXS cam2 src"; }

/* the stub library: hands `line` out once, cut to the buffer as the header says */
static const char *line = nullptr;
static size_t asked_len = 0;
size_t cbjxs_take_window_line(cbjxs_receiver *, char *buf, size_t len)
{
	asked_len = len;
	if (!line)
		return 0;
	snprintf(buf, len, "%s", line);
	line = nullptr;
	return strlen(buf);
}

LIFTED

int main()
{
	jxs_source s{nullptr};
	cbjxs_receiver *rx = nullptr;
	jxs_log_window(&s, rx); /* no window yet: nothing logged */
	if (asked_len != 2048)
		return 10;
	/* a % in the line is text, never a format */
	line = "jxs recv: fps=30.00 latency_ms_p50/p99/max=41.0/52.5/60.1 first_arrival_ms_p50/max=22.0/31.0 100%s";
	jxs_log_window(&s, rx);
	jxs_log_window(&s, rx); /* taken: once */
	static char full[2048];
	memset(full, 'x', sizeof full - 1);
	line = full;
	jxs_log_window(&s, rx); /* the longest line fits whole */
	return 0;
}
"#;

/// The shipped `jxs_log_window`, compiled against the pinned header and run on a stub library.
#[test]
fn each_window_line_is_logged_once_with_its_input() {
    let src = repo(SOURCE);
    let f = function(&src, "static void jxs_log_window(");
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("jxs_window_line_163_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(&harness, HARNESS.replace("LIFTED", &format!("{f}\n}}\n")))
        .expect("write the harness");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let out = std::process::Command::new(&cxx)
        .args([
            "-std=gnu++17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Werror",
            "-O1",
        ])
        .arg("-I")
        .arg(vstack::path("jxs/recv-ffi/include"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#163: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#163: the lifted jxs_log_window does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#163: the harness did not run");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "obs#163: the harness failed with {:?}:\n{stdout}",
        run.status.code()
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "obs#163: one log line a window:\n{stdout}");
    assert_eq!(
        lines[0],
        "[300] jxs-recv 'JXS cam2 src': jxs recv: fps=30.00 latency_ms_p50/p99/max=41.0/52.5/60.1 first_arrival_ms_p50/max=22.0/31.0 100%s"
    );
    assert_eq!(
        lines[1],
        format!("[300] jxs-recv 'JXS cam2 src': {}", "x".repeat(2047)),
        "obs#163: a 2047-byte line is logged whole"
    );
    let _ = fs::remove_dir_all(&dir);
}
