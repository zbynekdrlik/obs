//! obs#124 (vstack v0.1.27, vstack#45, send ABI 5): the program output's sender threads get
//! camera-box's scheduling. The jxs-output.json keys `send_slice_100us`, `send_fifo_prio` and
//! `send_nice` (all 0 = as before) go into `cbjxs_send_config`, clamped by `jxs-output-decide.h`
//! (its checks are in tests/jxs-output-retry). ABI 5 grows the config from 32 to 40 bytes, so the
//! output must be built against the pinned header: the harness below compiles against it and
//! checks the size and the field offsets that the plugin's compiled config relies on.

#[path = "support/vstack.rs"]
mod vstack;

use std::fs;
use std::path::Path;
use std::process::Command;

const SOURCE: &str = "vendor/distroav/src/jxs-output.cpp";
const HEADER: &str = "jxs/send-ffi/include/camera_box_jxs_send.h";

fn repo(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("obs#124: read {rel}: {e}"))
}

/// `src` from `start` to the end of the function that follows it (`\n}\n`).
fn lift<'a>(src: &'a str, start: &str) -> &'a str {
    let a = src
        .find(start)
        .unwrap_or_else(|| panic!("obs#124: `{start}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#124: `{start}` does not end"));
    &src[a..a + b + 3]
}

#[test]
fn the_pinned_sender_abi_has_the_sched_config() {
    let header = vstack::read(HEADER);
    let abi: u32 = header
        .split("#define CBJXS_SEND_ABI_VERSION ")
        .nth(1)
        .and_then(|rest| rest.split('u').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("obs#124: the pinned header has no CBJXS_SEND_ABI_VERSION");
    assert!(
        abi >= 5,
        "obs#124: the pinned vstack's send ABI is {abi}, below 5"
    );
    for field in [
        "uint8_t send_slice_100us;",
        "uint8_t send_fifo_prio;",
        "int8_t send_nice;",
    ] {
        assert!(
            header.contains(field),
            "obs#124: cbjxs_send_config has no `{field}` at the pinned vstack"
        );
    }
}

const HARNESS: &str = r#"
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include "camera_box_jxs_send.h"
#include "jxs-output-decide.h"

static_assert(sizeof(cbjxs_send_config) == 40, "ABI 5: cbjxs_send_config is 40 bytes");
static_assert(offsetof(cbjxs_send_config, send_slice_100us) == 23, "send_slice_100us took reserved's byte");
static_assert(offsetof(cbjxs_send_config, send_fifo_prio) == 32, "send_fifo_prio follows resend_cap");
static_assert(offsetof(cbjxs_send_config, send_nice) == 33, "send_nice follows send_fifo_prio");

int main()
{
	/* the plugin's path: a jxs-output.json value, clamped, into a zeroed config */
	cbjxs_send_config cfg = {};
	cfg.send_slice_100us = cb_jxs_out_send_slice_100us(3);
	cfg.send_fifo_prio = cb_jxs_out_send_fifo_prio(500);
	cfg.send_nice = cb_jxs_out_send_nice(-30);
	unsigned zero = 0;
	for (unsigned char b : cfg.reserved)
		zero += b;
	printf("slice=%u fifo=%u nice=%d reserved_sum=%u\n", (unsigned)cfg.send_slice_100us,
	       (unsigned)cfg.send_fifo_prio, (int)cfg.send_nice, zero);
	return 0;
}
"#;

#[test]
fn the_clamped_settings_fit_the_abi5_config() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("obs124-sched-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("h.cpp");
    fs::write(&src, HARNESS).unwrap();
    let bin = dir.join("h");
    let include = vstack::root().join("jxs/send-ffi/include");
    let out = Command::new("g++")
        .args([
            "-std=gnu++17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Werror",
            "-I",
        ])
        .arg(&include)
        .arg("-I")
        .arg(root.join("vendor/distroav/src"))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#124: run g++");
    assert!(
        out.status.success(),
        "obs#124: the harness does not compile against the pinned header:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#124: run the harness");
    assert!(run.status.success(), "obs#124: the harness failed");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "slice=3 fifo=89 nice=-20 reserved_sum=0",
        "obs#124: a clamped setting must land in the config inside the library's bounds"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The settings reach the sender's config before the open, and the start line prints them.
#[test]
fn the_sched_settings_reach_the_sender_config() {
    // Line comments out, so a commented-out assignment does not count (the source has no `//`
    // inside a string literal).
    let src: String = repo(SOURCE)
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let src = src.as_str();
    // The config starts zeroed, so ABI 5's reserved[6] goes to the library as 0.
    let start = lift(src, "static bool jxs_output_start(");
    let zeroed = start
        .find("cbjxs_send_config cfg = {};")
        .expect("obs#124: jxs_output_start must zero cbjxs_send_config (`cfg = {}`)");
    assert!(
        start.find("cfg.").is_some_and(|first| zeroed < first),
        "obs#124: cfg must be zeroed before its first field is set"
    );
    for (key, prop) in [
        ("send_slice_100us", "PROP_SEND_SLICE_100US"),
        ("send_fifo_prio", "PROP_SEND_FIFO_PRIO"),
        ("send_nice", "PROP_SEND_NICE"),
    ] {
        assert!(
            src.contains(&format!("#define {prop} \"{key}\"")),
            "obs#124: the jxs-output.json key is {key}"
        );
        let defaults = lift(src, "static void jxs_output_getdefaults(");
        assert!(
            defaults.contains(&format!("obs_data_set_default_int(settings, {prop}, 0);")),
            "obs#124: {key} must default to 0 (as before)"
        );
        let update = lift(src, "static void jxs_output_update(");
        assert!(
            update.contains(&format!(
                "o->{key} = cb_jxs_out_{key}(obs_data_get_int(settings, {prop}));"
            )),
            "obs#124: jxs_output_update does not read {key} through its clamp"
        );
        let start = lift(src, "static bool jxs_output_start(");
        let set = start
            .find(&format!("cfg.{key} = o->{key};"))
            .unwrap_or_else(|| panic!("obs#124: jxs_output_start does not put {key} into cfg"));
        let open = start
            .find("cbjxs_send_open(&cfg")
            .expect("obs#124: no cbjxs_send_open in jxs_output_start");
        assert!(
            set < open,
            "obs#124: {key} must be in cfg before cbjxs_send_open"
        );
        assert!(
            start[open..].contains(&format!("cfg.{key}")),
            "obs#124: the start line does not print {key}"
        );
    }
}
