//! obs#164 (vstack#97): the JPEG XS camera inputs repeated pictures on strih-pp because their threads
//! waited for a core at nice 0. The `jxs-source` thread takes `jxs_nice` (default -5, like
//! `jxs-send`'s `send_nice`; 0 = unchanged) before `cbjxs_open`, so the threads the library starts
//! from it (`jxs-recv`, the decoder's `jxd-*`) inherit it. A changed value reopens the receiver: a
//! running thread keeps the nice it was created with. A refusal is a warning, never a failed open.
//!
//! The harness runs the shipped `cb_jxs_nice` and the lifted `jxs_apply_nice` on a real thread.

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-source.cpp";

fn source() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(SOURCE)).unwrap_or_else(|e| panic!("obs#164: read {SOURCE}: {e}"))
}

/// One function of `src` from `signature` through its closing brace.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#164: `{signature}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#164: `{signature}` does not end"));
    &src[a..a + b + 3]
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_nice_is_set_before_the_open_and_a_change_reopens() {
    let src = source();
    let body = squash(function(&src, "static void jxs_thread("));
    let change = body
        .find("if (nice == 0) nice = start_nice; if (nice != asked_nice) {")
        .expect("obs#164: jxs_thread does not follow jxs_nice");
    let apply = body
        .find("jxs_apply_nice(s, nice)")
        .expect("obs#164: jxs_thread never sets its nice");
    let open = body
        .find("rx = cbjxs_open(")
        .expect("obs#164: no cbjxs_open in jxs_thread");
    assert!(
        change < apply && apply < open,
        "obs#164: the nice must be set before cbjxs_open (the library's threads inherit it)"
    );
    let branch = &body[change..open];
    assert!(
        branch.contains("asked_nice = nice;")
            && branch
                .contains("const int had_nice = getpriority(PRIO_PROCESS, 0); if (jxs_apply_nice(s, nice) && rx && nice != had_nice) { cbjxs_close(rx); rx = nullptr; }"),
        "obs#164: a change is asked for once, and only a taken one closes the receiver: {branch}"
    );
    assert!(
        body.contains(
            "const int start_nice = getpriority(PRIO_PROCESS, 0); int asked_nice = start_nice;"
        ) && body.contains(
            "int nice = 0; const cb_jxs_config cfg = jxs_read_config(s, &gen, sender, &nice);"
        ),
        "obs#164: the setting is read every loop, and 0 = the nice the thread started with"
    );
    let flat = squash(&src);
    for needle in [
        "#define PROP_JXS_NICE \"jxs_nice\"",
        "obs_data_set_default_int(settings, PROP_JXS_NICE, CB_JXS_NICE_DEFAULT);",
        "obs_properties_add_int(props, PROP_JXS_NICE,",
        "if (nice) *nice = s->nice;",
        "s->config = cfg; s->nice = cb_jxs_nice(obs_data_get_int(settings, PROP_JXS_NICE));",
    ] {
        assert!(flat.contains(needle), "{SOURCE}: obs#164 lost `{needle}`");
    }
}

const HARNESS: &str = r#"
#include <cerrno>
#include <cstdio>
#include <cstring>
#include <thread>
#include <sys/resource.h>
#include "jxs-source-decide.h"

#define LOG_WARNING 200
#define LOG_INFO 300
static int warnings = 0, infos = 0;
#define obs_log(level, ...) ((level) == LOG_WARNING ? warnings++ : infos++, printf(__VA_ARGS__), printf("\n"))
struct jxs_source {
	void *source;
};
static const char *obs_source_get_name(void *) { return "JXS cam4 src"; }

static bool refuse = false;
static int test_setpriority(int which, id_t who, int n)
{
	if (refuse) {
		errno = EACCES;
		return -1;
	}
	return setpriority(which, who, n);
}
#define setpriority(which, who, n) test_setpriority(which, who, n)

LIFTED_APPLY

int main()
{
	if (CB_JXS_NICE_DEFAULT != -5) return 10;
	if (cb_jxs_nice(-5) != -5 || cb_jxs_nice(0) != 0 || cb_jxs_nice(7) != 7) return 11;
	if (cb_jxs_nice(-21) != -20 || cb_jxs_nice(20) != 19) return 12;
	if (cb_jxs_nice(-5000000000LL) != -20 || cb_jxs_nice(5000000000LL) != 19) return 13;

	const int before = getpriority(PRIO_PROCESS, 0);
	if (before > 10) return 14; /* the test needs room above its own nice */
	const int want = before + 5; /* raising the nice needs no right */
	jxs_source s = {nullptr};
	int own = -100, child = -100;
	bool taken = false;
	std::thread([&] {
		taken = jxs_apply_nice(&s, want);
		own = getpriority(PRIO_PROCESS, 0);
		std::thread([&] { child = getpriority(PRIO_PROCESS, 0); }).join();
	}).join();
	if (!taken || own != want) return 20;
	if (child != want) return 21; /* the library's threads inherit it */
	if (getpriority(PRIO_PROCESS, 0) != before) return 22; /* only that thread */
	if (infos != 1 || warnings != 0) return 23;

	refuse = true;
	if (jxs_apply_nice(&s, -5)) return 31;
	if (infos != 1 || warnings != 1) return 30;
	return 0;
}
"#;

#[test]
fn the_thread_and_its_children_take_the_nice_and_a_refusal_is_a_warning() {
    let src = source();
    let apply = function(&src, "static bool jxs_apply_nice(");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("jxs_source_nice_164_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(&harness, HARNESS.replace("LIFTED_APPLY", apply)).expect("write the harness");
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
        .unwrap_or_else(|e| panic!("obs#164: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#164: the lifted jxs_apply_nice does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#164: the harness did not run");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "obs#164: harness exit {:?}:\n{stdout}",
        run.status.code()
    );
    assert!(
        stdout.contains("nice -5 refused") && stdout.contains("JXS cam4 src"),
        "obs#164: the refusal names the source and the value:\n{stdout}"
    );
}
