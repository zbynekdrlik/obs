//! obs#163: the program JPEG XS output dropped frames (`dropped_busy`) once v0.4.92 and v0.4.93 ran
//! the graphics and Dante threads at nice -5: the sender's feed and encoder threads (`jxs-feed`,
//! `jxs-open`, the encoder's `jxe-*`) stayed at nice 0 and their first coded slice came 27-48 ms
//! late instead of 3-5 ms (strih-snv 21.12.2026). Only `jxs-send` had a nice of its own
//! (`send_nice`). `jxs_output_start` now gives the thread that calls `cbjxs_send_open` the
//! jxs-output.json key `encoder_nice` (default -5, 0 = unchanged) and gives it back its own nice
//! right after: the threads the library starts from that call inherit it. A refusal is a warning
//! and the sender opens as before.
//!
//! The harness runs the shipped clamp and the lifted `jxs_output_take_nice` /
//! `jxs_output_restore_nice` on a real thread.

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-output.cpp";

fn source() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(SOURCE)).unwrap_or_else(|e| panic!("obs#163: read {SOURCE}: {e}"))
}

/// One function of `src` from `signature` through its closing brace.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#163: `{signature}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#163: `{signature}` does not end"));
    &src[a..a + b + 3]
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_sender_opens_at_the_encoder_nice_and_the_caller_gets_its_own_back() {
    let src = source();
    let start = squash(function(&src, "static bool jxs_output_start("));
    let take = start
        .find("const bool niced = jxs_output_take_nice(o, encoder_nice, &had_nice);")
        .expect("obs#163: jxs_output_start does not take the encoder nice");
    let open = start
        .find("cbjxs_sender *tx = cbjxs_send_open(&cfg, err, sizeof err);")
        .expect("obs#163: no cbjxs_send_open in jxs_output_start");
    let restore = start
        .find("if (niced) jxs_output_restore_nice(o, had_nice);")
        .expect("obs#163: jxs_output_start does not give the caller its nice back");
    let failed = start
        .find("if (!tx) return jxs_output_start_failed(")
        .expect("obs#163: the failed open path moved");
    assert!(
        take < open && open < restore && restore < failed,
        "obs#163: the nice is taken just before cbjxs_send_open and given back right after it, \
         before either path leaves"
    );
    assert!(
        start.contains("encoder_nice = o->encoder_nice;"),
        "obs#163: the start reads encoder_nice with the other settings"
    );
    let flat = squash(&src);
    for needle in [
        "#define PROP_ENCODER_NICE \"encoder_nice\"",
        "obs_data_set_default_int(settings, PROP_ENCODER_NICE, CB_JXS_OUT_ENCODER_NICE_DEFAULT);",
        "obs_properties_add_int(props, PROP_ENCODER_NICE,",
        "o->encoder_nice = cb_jxs_out_encoder_nice(obs_data_get_int(settings, PROP_ENCODER_NICE));",
    ] {
        assert!(flat.contains(needle), "{SOURCE}: obs#163 lost `{needle}`");
    }
}

const HARNESS: &str = r#"
#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <thread>
#include <sys/resource.h>
#include "jxs-output-decide.h"

#define LOG_WARNING 200
#define LOG_INFO 300
static int warnings = 0, infos = 0;
#define obs_log(level, ...) ((level) == LOG_WARNING ? warnings++ : infos++, printf(__VA_ARGS__), printf("\n"))
struct jxs_output {
	void *output;
};
static const char *obs_output_get_name(void *) { return "camera-box JPEG XS program"; }

static bool refuse = false;
static int last_set = 1000; /* the last nice asked for */
static int test_setpriority(int which, id_t who, int n)
{
	last_set = n;
	if (refuse) {
		errno = EACCES;
		return -1;
	}
	return setpriority(which, who, n);
}
#define setpriority(which, who, n) test_setpriority(which, who, n)

LIFTED_TAKE
LIFTED_RESTORE

int main()
{
	if (CB_JXS_OUT_ENCODER_NICE_DEFAULT != -5) return 10;
	if (cb_jxs_out_encoder_nice(-5) != -5 || cb_jxs_out_encoder_nice(0) != 0 || cb_jxs_out_encoder_nice(7) != 7)
		return 11;
	if (cb_jxs_out_encoder_nice(-21) != -20 || cb_jxs_out_encoder_nice(20) != 19) return 12;
	if (cb_jxs_out_encoder_nice(-5000000000LL) != -20 || cb_jxs_out_encoder_nice(5000000000LL) != 19) return 13;

	const int before = getpriority(PRIO_PROCESS, 0);
	if (before > 10) return 14; /* the test needs room above its own nice */
	const int want = before + 5; /* raising the nice needs no right */
	jxs_output o = {nullptr};
	int had = -100, during = -100, child = -100, after = -100;
	bool niced = false;
	std::thread([&] {
		niced = jxs_output_take_nice(&o, want, &had);
		during = getpriority(PRIO_PROCESS, 0);
		/* stands in for the threads cbjxs_send_open starts (jxs-open, jxs-feed, jxs-send) */
		std::thread([&] { child = getpriority(PRIO_PROCESS, 0); }).join();
		if (niced)
			jxs_output_restore_nice(&o, had);
		after = getpriority(PRIO_PROCESS, 0);
	}).join();
	if (!niced || had != before || during != want) return 20;
	if (child != want) return 21; /* the library's threads inherit it */
	/* The restore asks for the thread's own nice. On the boxes it raises the nice (-5 back to 0),
	 * which needs no right. Here it lowers it (5 back to 0), which needs RLIMIT_NICE or
	 * CAP_SYS_NICE (dev1 and CI have neither): then the thread keeps the nice and one warning
	 * says so. */
	if (last_set != before) return 22;
	if (after != before && after != want) return 25;
	const int restore_warnings = after == before ? 0 : 1;
	if (getpriority(PRIO_PROCESS, 0) != before) return 23; /* only that thread */
	if (infos != 1 || warnings != restore_warnings) return 24;

	/* 0 = unchanged: nothing is asked, nothing to give back */
	bool zero = true;
	std::thread([&] {
		zero = jxs_output_take_nice(&o, 0, &had);
		during = getpriority(PRIO_PROCESS, 0);
	}).join();
	if (zero || during != before || infos != 1 || warnings != restore_warnings) return 30;

	/* a refusal is one warning; the sender opens at the caller's nice, nothing to give back */
	refuse = true;
	bool refused = true;
	std::thread([&] { refused = jxs_output_take_nice(&o, -5, &had); }).join();
	if (refused) return 40;
	if (infos != 1 || warnings != restore_warnings + 1) return 41;
	return 0;
}
"#;

#[test]
fn the_opening_thread_and_its_children_take_the_nice_and_a_refusal_is_a_warning() {
    let src = source();
    let take = function(&src, "static bool jxs_output_take_nice(");
    let restore = function(&src, "static void jxs_output_restore_nice(");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "jxs_output_encoder_nice_163_{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(
        &harness,
        HARNESS
            .replace("LIFTED_TAKE", take)
            .replace("LIFTED_RESTORE", restore),
    )
    .expect("write the harness");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let out = std::process::Command::new(&cxx)
        .args([
            "-std=gnu++17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Wformat-signedness",
            "-Werror",
            "-pthread",
        ])
        .arg("-I")
        .arg(root.join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#163: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#163: the lifted nice functions do not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#163: the harness did not run");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "obs#163: harness exit {:?}:\n{stdout}",
        run.status.code()
    );
    assert!(
        stdout.contains("nice -5 refused") && stdout.contains("camera-box JPEG XS program"),
        "obs#163: the refusal names the output and the value:\n{stdout}"
    );
}
