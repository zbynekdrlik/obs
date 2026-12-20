//! obs#134 part 2 (vstack v0.1.28, vstack#47, receiver ABI 8; camera-box#1561): a JPEG XS input
//! takes datagrams only from its declared sender. Each jxs source carries `jxs_sender` (a dotted
//! IPv4, "" = anyone, today's behaviour); it is handed to `cbjxs_set_sender` right after
//! `cbjxs_open`, and a changed value is applied to the open receiver without a reopen (the call
//! is valid at any time). A refused address is named and never widens the filter: the source keeps
//! the last address the library accepted, also across a reopen (review of the v0.4.77 work). A value
//! too long for the field is refused the same way (the previous value stays).
//! The window line carries this window's `foreign_sender=` next to `foreign=`.
//!
//! The gate runs the shipped code against the pinned vstack header: `cb_jxs_sender_setting`
//! (jxs-source-decide.h) and the lifted `jxs_apply_sender` with a stub library, compiled with
//! `-Wformat=2 -Wformat-signedness -Werror`.

#[path = "support/vstack.rs"]
mod vstack;

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-source.cpp";
const HEADER: &str = "jxs/recv-ffi/include/camera_box_jxs.h";

fn repo(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("obs#134: read {rel}: {e}"))
}

/// One function of `src` from `signature` to its closing `\n}\n`.
fn function<'a>(src: &'a str, signature: &str) -> &'a str {
    let a = src
        .find(signature)
        .unwrap_or_else(|| panic!("obs#134: `{signature}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#134: `{signature}` does not end"));
    &src[a..a + b]
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_pinned_receiver_abi_declares_the_sender_filter() {
    let header = vstack::read(HEADER);
    let abi: u32 = header
        .split("#define CBJXS_ABI_VERSION ")
        .nth(1)
        .and_then(|rest| rest.split('u').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("obs#134: the pinned header has no CBJXS_ABI_VERSION");
    assert!(
        abi >= 8,
        "obs#134: the pinned vstack's receiver ABI is {abi}, below 8"
    );
    assert!(
        header.contains("int cbjxs_set_sender(cbjxs_receiver *rx, const char *ipv4);"),
        "obs#134: the pinned header does not declare cbjxs_set_sender"
    );
    assert!(
        header.contains("uint64_t foreign_sender;"),
        "obs#134: the pinned cbjxs_stats has no foreign_sender"
    );
}

/// The sender is set right after the open (after the hold), before the first datagram is read;
/// a changed sender goes to the open receiver, never through a reopen.
#[test]
fn the_sender_is_set_after_the_open_and_follows_a_change_without_a_reopen() {
    let src = repo(SOURCE);
    let body = function(&src, "static void jxs_thread(");
    let open = body
        .find("rx = cbjxs_open(")
        .expect("obs#134: no cbjxs_open in jxs_thread");
    let hold = body
        .find("jxs_apply_hold(s, rx, cfg);")
        .expect("obs#134: no jxs_apply_hold in jxs_thread");
    let at_open = body
        .find("jxs_apply_sender(s, rx, sender, applied_sender, true);")
        .expect("obs#134: jxs_thread never sets the sender at the open");
    let next = body
        .find("cbjxs_next_frame(")
        .expect("obs#134: no cbjxs_next_frame in jxs_thread");
    assert!(
        open < hold && hold < at_open && at_open < next,
        "obs#134: the sender must be set after cbjxs_open and the hold, before the first cbjxs_next_frame"
    );
    let flat = squash(body);
    assert!(
        flat.contains("jxs_apply_sender(s, rx, sender, applied_sender, true); memcpy(open_sender, sender, sizeof open_sender);"),
        "obs#134: the open must record the setting it handed over (open_sender)"
    );
    let read = squash(function(&src, "static cb_jxs_config jxs_read_config("));
    let lock = read
        .find("std::lock_guard<std::mutex> lock(s->config_mutex);")
        .expect("obs#134: jxs_read_config takes no lock");
    let copy = read
        .find("memcpy(sender, s->sender, CB_JXS_SENDER_MAX);")
        .expect("obs#134: jxs_read_config does not copy the sender");
    assert!(
        lock < copy,
        "obs#134: the sender must be copied under the config lock"
    );
    let change = flat
        .find("if (rx && strcmp(sender, open_sender) != 0) {")
        .expect("obs#134: a changed sender is not applied to the open receiver");
    let tail = &flat[change..];
    let end = tail.find('}').unwrap();
    let branch = &tail[..end];
    assert!(
        branch.contains("jxs_apply_sender(s, rx, sender, applied_sender, false);")
            && branch.contains("memcpy(open_sender, sender, sizeof open_sender);")
            && !branch.contains("cbjxs_close"),
        "obs#134: a changed sender must be set on the open receiver once (open_sender follows), without a reopen: {branch}"
    );
    // the setting is stored with the config, read every loop, and defaults to anyone
    let flat_src = squash(&src);
    for needle in [
        "#define PROP_JXS_SENDER \"jxs_sender\"",
        "obs_data_set_default_string(settings, PROP_JXS_SENDER, \"\");",
        "cb_jxs_sender_setting(sender, sizeof sender, obs_data_get_string(settings, PROP_JXS_SENDER))",
        // one lock: the config and the sender are read together
        "jxs_read_config(s, &gen, sender, &nice);",
        // a too-long value is refused: the previous sender stays
        "if (sender_ok) memcpy(s->sender, sender, sizeof sender);",
        // the window line: this window's foreign_sender delta next to foreign=
        "\" foreign=%\" PRIu64 \" foreign_sender=%\" PRIu64",
        "now.foreign_sender - prev.foreign_sender",
    ] {
        assert!(
            flat_src.contains(needle),
            "{SOURCE}: obs#134 lost `{needle}`"
        );
    }
}

const HARNESS: &str = r#"
#include <cinttypes>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include "camera_box_jxs.h"
#include "jxs-source-decide.h"

#define LOG_WARNING 200
#define LOG_INFO 300
#define obs_log(level, ...) ((void)(level), printf(__VA_ARGS__), printf("\n"))

struct jxs_source {
	void *source;
};
static const char *obs_source_get_name(void *) { return "PGM"; }
struct stub_state {
	void publish_window(const void *, uint32_t, uint32_t, uint64_t, uint64_t, uint64_t, uint64_t, int64_t) {}
};
static stub_state state_;
static stub_state &cb_jxs_state() { return state_; }

/* the stub library: records each call, answers with `next_ret` */
static int calls = 0;
static bool last_null = false;
static char last_sender[64] = "";
/* the library refuses any address with "999" in it; poisoned = every call fails (a panic) */
static bool poisoned = false;
int cbjxs_set_sender(cbjxs_receiver *, const char *ipv4)
{
	calls++;
	last_null = ipv4 == nullptr;
	snprintf(last_sender, sizeof last_sender, "%s", ipv4 ? ipv4 : "");
	return (poisoned || (ipv4 && strstr(ipv4, "999"))) ? -2 : 0;
}
size_t cbjxs_take_error(cbjxs_receiver *, char *buf, size_t len)
{
	return (size_t)snprintf(buf, len, "%s", "sender '10.0.0.999' is not an IPv4 address");
}

LIFTED_APPLY

LIFTED_STATUS

int main()
{
	/* the setting: blanks trimmed, "" = anyone, a too-long value refused (and stored as "") */
	char v[CB_JXS_SENDER_MAX];
	if (!cb_jxs_sender_setting(v, sizeof v, "  10.77.9.21 ") || strcmp(v, "10.77.9.21") != 0) return 10;
	if (!cb_jxs_sender_setting(v, sizeof v, "") || v[0] != '\0') return 11;
	if (!cb_jxs_sender_setting(v, sizeof v, nullptr) || v[0] != '\0') return 12;
	if (!cb_jxs_sender_setting(v, sizeof v, " \t ") || v[0] != '\0') return 13;
	char longv[100];
	memset(longv, '1', 99);
	longv[99] = '\0';
	if (cb_jxs_sender_setting(v, sizeof v, longv) || v[0] != '\0') return 14;

	jxs_source s = {nullptr};
	cbjxs_receiver *rx = (cbjxs_receiver *)&s;
	char applied[CB_JXS_SENDER_MAX] = "";
	/* 1. at the open, anyone = no call (the library's default) */
	jxs_apply_sender(&s, rx, "", applied, true);
	if (calls != 0 || applied[0] != '\0') return 20;
	/* 2. at the open, a declared sender (line 1) */
	jxs_apply_sender(&s, rx, "10.77.9.21", applied, true);
	if (calls != 1 || last_null || strcmp(last_sender, "10.77.9.21") != 0 || strcmp(applied, "10.77.9.21") != 0) return 21;
	/* 3. a change back to anyone on the open receiver: NULL (line 2) */
	jxs_apply_sender(&s, rx, "", applied, false);
	if (calls != 2 || !last_null || applied[0] != '\0') return 22;
	/* 4. a declared sender again (line 3), then a refused change: the filter stays (line 4) */
	jxs_apply_sender(&s, rx, "10.77.9.21", applied, false);
	jxs_apply_sender(&s, rx, "10.0.0.999", applied, false);
	if (calls != 4 || strcmp(applied, "10.77.9.21") != 0) return 23;
	/* 5. a reopen with the refused setting: the last accepted sender is set again, never anyone (line 5) */
	jxs_apply_sender(&s, rx, "10.0.0.999", applied, true);
	if (calls != 6 || last_null || strcmp(last_sender, "10.77.9.21") != 0 || strcmp(applied, "10.77.9.21") != 0) return 24;

	/* 6. a reopen where setting the last accepted sender fails too (a poisoned receiver): the target
	 * stays, so the next fresh receiver gets it again, never anyone (line 6) */
	poisoned = true;
	jxs_apply_sender(&s, rx, "10.0.0.999", applied, true);
	if (calls != 8 || strcmp(applied, "10.77.9.21") != 0) return 25;
	poisoned = false;
	jxs_apply_sender(&s, rx, "10.0.0.999", applied, true); /* line 7 */
	if (calls != 10 || strcmp(last_sender, "10.77.9.21") != 0 || strcmp(applied, "10.77.9.21") != 0) return 26;

	/* the window line: foreign and foreign_sender each print their own delta (line 8) */
	cbjxs_stats prev = {}, now = {};
	prev.foreign = 1;
	now.foreign = 4;
	prev.foreign_sender = 2;
	now.foreign_sender = 9;
	cbjxs_hold_stats h = {}, hp = {};
	jxs_log_status(&s, now, prev, 5.0, 1920, 1080, 0, h, hp);
	return 0;
}
"#;

#[test]
fn jxs_apply_sender_sets_names_and_resets_the_filter() {
    let src = repo(SOURCE);
    let apply = function(&src, "static void jxs_apply_sender(");
    let status = function(&src, "static void jxs_log_status(");
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("jxs_sender_134_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(
        &harness,
        HARNESS
            .replace("LIFTED_APPLY", &format!("{apply}\n}}\n"))
            .replace("LIFTED_STATUS", &format!("{status}\n}}\n")),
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
            "-O1",
        ])
        .arg("-I")
        .arg(vstack::path("jxs/recv-ffi/include"))
        .arg("-I")
        .arg(root.join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#134: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#134: the lifted jxs_apply_sender does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#134: the harness did not run");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "obs#134: the harness failed with {:?}:\n{stdout}",
        run.status.code()
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        8,
        "obs#134: seven sender lines and one window line expected:\n{stdout}"
    );
    for (i, want) in [
        "jxs-source 'PGM': takes datagrams only from 10.77.9.21",
        "jxs-source 'PGM': takes datagrams from any sender",
        "jxs-source 'PGM': takes datagrams only from 10.77.9.21",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            lines[i].contains(want),
            "obs#134: line {i}: want `{want}`: {}",
            lines[i]
        );
    }
    for i in [3, 4, 6] {
        assert!(
            lines[i].contains(
                "sender \"10.0.0.999\" refused (-2): sender '10.0.0.999' is not an IPv4 address"
            ) && lines[i].contains("keeps taking datagrams only from 10.77.9.21"),
            "obs#134: a refused sender is named and the last accepted one kept: {}",
            lines[i]
        );
    }
    assert!(
        lines[5].contains("sender \"10.0.0.999\" refused (-2)")
            && lines[5].contains("setting 10.77.9.21 again failed too")
            && lines[5].contains("takes nothing until it reopens"),
        "obs#134: a failed re-set is named truthfully: {}",
        lines[5]
    );
    assert!(
        lines[7].contains(" foreign=3 foreign_sender=7 camera="),
        "obs#134: the window line carries this window's foreign and foreign_sender deltas: {}",
        lines[7]
    );
}
