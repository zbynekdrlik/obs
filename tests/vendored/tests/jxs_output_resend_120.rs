//! obs#120 (vstack v0.1.25, vstack#38, send ABI 4): the program output resends to a receiver that
//! holds its frames. Its settings `resend_hold_ms` / `resend_cap` (jxs-output.json keys, 0 = off)
//! go into `cbjxs_send_config`. The resend counters are not in `cbjxs_send_stats`: only the
//! sender's own status line carries them, and the output drops that line to log its own. So the
//! forwarder keeps the line's five resend words and the output's window line ends with them.
//!
//! The gate runs the shipped `jxs_output_forward_log` and `jxs_output_log_status`, lifted from
//! `vendor/distroav/src/jxs-output.cpp` and compiled with `-Wformat=2 -Wformat-signedness -Werror`
//! against the pinned vstack send header, on a sender line in vstack v0.1.25's own format.

#[path = "support/vstack.rs"]
mod vstack;

use std::fs;
use std::path::Path;

const SOURCE: &str = "vendor/distroav/src/jxs-output.cpp";
const HEADER: &str = "jxs/send-ffi/include/camera_box_jxs_send.h";

fn repo(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("obs#120: read {rel}: {e}"))
}

/// `src` from `start` to the end of the function that follows it (`\n}\n`).
fn lift<'a>(src: &'a str, start: &str) -> &'a str {
    let a = src
        .find(start)
        .unwrap_or_else(|| panic!("obs#120: `{start}` not in {SOURCE}"));
    let b = src[a..]
        .find("\n}\n")
        .unwrap_or_else(|| panic!("obs#120: `{start}` does not end"));
    &src[a..a + b + 3]
}

#[test]
fn the_pinned_sender_abi_has_the_resend_config() {
    let header = vstack::read(HEADER);
    let abi: u32 = header
        .split("#define CBJXS_SEND_ABI_VERSION ")
        .nth(1)
        .and_then(|rest| rest.split('u').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("obs#120: the pinned header has no CBJXS_SEND_ABI_VERSION");
    assert!(
        abi >= 4,
        "obs#120: the pinned vstack's send ABI is {abi}, below 4"
    );
    assert!(
        header.contains("uint16_t resend_hold_ms;") && header.contains("uint16_t resend_cap;"),
        "obs#120: cbjxs_send_config has no resend_hold_ms / resend_cap at the pinned vstack"
    );
}

const HARNESS: &str = r#"
#include <cinttypes>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <mutex>
#include "camera_box_jxs_send.h"
#include "jxs-output-decide.h"

#define LOG_ERROR 100
#define LOG_WARNING 200
#define LOG_INFO 300
#define obs_log(level, ...) ((void)(level), printf(__VA_ARGS__), printf("\n"))

struct jxs_output {
	void *output;
	uint64_t offered, taken, not_taken, refused, stamp_dup;
};
static const char *obs_output_get_name(void *) { return "camera-box JPEG XS program"; }
struct stub_state {
	void publish_window(const void *, uint32_t, uint32_t, uint64_t, uint64_t, uint64_t, uint64_t, int64_t) {}
};
static stub_state state_;
static stub_state &cb_jxs_state() { return state_; }

LIFTED_FORWARD

LIFTED_STATUS

int main()
{
	jxs_output o{nullptr, 150, 150, 0, 0, 0};
	cbjxs_send_stats st{};
	st.window_s = 5.0;
	st.frames = 150;
	/* before the sender's first status line: five dashes */
	jxs_output_log_status(&o, st);
	/* a forwarded line goes on; the status line is kept, not logged */
	jxs_output_forward_log(CBJXS_SEND_LOG_INFO, "jxs send: link ON to 10.77.9.204:7100");
	jxs_output_forward_log(CBJXS_SEND_LOG_INFO,
		"jxs send: fps=30.0 bpp=6 auto=on frames=150 dropped_busy=0 in_flight=1/3 fec_sent=300 fec_repaired=0"
		" slot_fills=0 enc_threads=7 slow_wait_ms=10.30 slow_coded_ms=102.00 slow_enc_cpu_ms=12.25 slow_send_minflt/majflt/nivcsw=1/0/2 slow_wholeproc_minflt/majflt/nivcsw=5/0/40 probe_us_avg/max=4.0/5.0"
		" resend_requests=3 resent=17 resend_missed=1 resend_capped=2 resend_fails=4"
		" pace_credit_sends=40 pace_restarts=2 pace_late_us_max=850.0 pace_train_bytes_max=65536"
		" datagram=1472 jumbo=off jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0 rx_slices_lost=0 rx_bpp_cap=0 rx_late=0 encode_load=0.31"
		" own_backlog_ms_max=41.3 own_backlogged=3 lateness_ms_avg=-0.37 (issue 1387)");
	jxs_output_log_status(&o, st);
	/* a line without the words (an older sender) keeps the last ones */
	jxs_output_forward_log(CBJXS_SEND_LOG_INFO, "jxs send: fps=30.0 bpp=6 (issue 1387)");
	jxs_output_log_status(&o, st);
	return 0;
}
"#;

/// obs#163: the pinned sender writes its slowest frame's words (vstack#35) right after `fec_repaired=` and
/// before the resend words, which is where the forwarder starts taking them.
#[test]
fn the_pinned_sender_line_has_the_slow_frame_words_before_the_resend_words() {
    let link = vstack::read("jxs/link/src/jxs_link.rs");
    assert!(
        link.contains("fec_repaired={} slot_fills={} {} {} {} {} rx_slices_lost={}"),
        "obs#163: the pinned vstack's status line no longer has slot_fills= and four word blocks after fec_repaired="
    );
    let args: Vec<&str> = link.split_whitespace().collect();
    assert!(
        args.windows(4).any(|w| w
            == [
                "self.slot_fills,",
                "self.split_text(),",
                "self.resend_text(),",
                "self.pace_stats_text(),"
            ]),
        "obs#163: the pinned vstack no longer writes slot_fills, the slow-frame split, then the resend and pace words: \
         update CB_JXS_OUT_RESEND_WORDS_NONE's order"
    );
    assert!(
        link.contains(
            "\"enc_threads={} slow_wait_ms={} slow_coded_ms={} slow_enc_cpu_ms={} \
             slow_send_minflt/majflt/nivcsw={} slow_wholeproc_minflt/majflt/nivcsw={} probe_us_avg/max={}\""
        ),
        "obs#163: the pinned vstack's slow-frame words (vstack#35) changed: update CB_JXS_OUT_RESEND_WORDS_NONE"
    );
}

/// obs#164: the pinned sender ends its line with the encoder's load, after the resend words; obs#163
/// (vstack#121): then its own backlog and the packet thread's lateness. CB_JXS_OUT_RESEND_WORDS_NONE
/// lists each of them by hand.
#[test]
fn the_pinned_sender_line_ends_with_encode_load_and_its_backlog_words() {
    let link = vstack::read("jxs/link/src/jxs_link.rs");
    assert!(
        link.contains(
            "rx_late={} encode_load={:.2} own_backlog_ms_max={} own_backlogged={} lateness_ms_avg={} (issue 1387)\""
        ),
        "obs#163: the pinned vstack's status line no longer ends with encode_load= own_backlog_ms_max= \
         own_backlogged= lateness_ms_avg=: update CB_JXS_OUT_RESEND_WORDS_NONE"
    );
}

/// obs#163 (vstack#121): after a stall of the host, the program sender used to read its own backlog
/// as congestion and step its pace down to the frame's bare need, where a picture took the whole
/// interval and the queue stayed for 15-30 s. The pinned sender floors its pace at its own measured
/// capacity (the frame plus the packet thread's lateness in 1/1.1 of the interval).
#[test]
fn the_pinned_sender_floors_its_pace_at_its_own_need() {
    let pace = vstack::read("jxs/link/src/jxs_link/pace_auto.rs");
    assert!(
        pace.contains(
            "pub fn sender_need_mbps(frame_wire_bytes: u64, fps: u32, lateness_us: u32) -> u64"
        ),
        "obs#163: the pinned vstack has no sender_need_mbps (vstack#121 is not in)"
    );
    assert!(
        pace.contains("let need = sender_need_mbps(i.frame_wire_bytes, i.fps, i.lateness_us);"),
        "obs#163: the pinned vstack's pace no longer floors at the sender's own need"
    );
}

#[test]
fn the_window_line_ends_with_the_sender_s_resend_words() {
    let src = repo(SOURCE);
    let forward = lift(&src, "static std::mutex g_resend_words_mutex;");
    let status = lift(&src, "static void jxs_output_log_status(");
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("jxs_output_resend_120_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(
        &harness,
        HARNESS
            .replace("LIFTED_FORWARD", forward)
            .replace("LIFTED_STATUS", status),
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
        .arg(vstack::path("jxs/send-ffi/include"))
        .arg("-I")
        .arg(root.join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#120: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#120: the lifted forwarder / status line do not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#120: the harness did not run");
    assert!(run.status.success(), "obs#120: the harness failed");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "obs#120: three window lines and one forwarded line expected (the sender's status lines are never logged):\n{stdout}"
    );
    assert!(
        lines[0].ends_with(
            " fec_repaired=0 slot_fills=- enc_threads=- slow_wait_ms=- slow_coded_ms=- slow_enc_cpu_ms=- \
             slow_send_minflt/majflt/nivcsw=-/-/- slow_wholeproc_minflt/majflt/nivcsw=-/-/- probe_us_avg/max=-/- \
             resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=- \
             pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=- \
             datagram=- jumbo=- jumbo_ups=- jumbo_downs=- jumbo_down=- probes=- \
             rx_slices_lost=- rx_bpp_cap=- rx_late=- encode_load=- \
             own_backlog_ms_max=- own_backlogged=- lateness_ms_avg=- (issue 1387)"
        ),
        "obs#120: before the sender's first line the words read `-`: {}",
        lines[0]
    );
    assert_eq!(
        lines[1],
        "jxs-output: jxs send: link ON to 10.77.9.204:7100"
    );
    // obs#140: the pace words ride along (vstack#37 reads pace_credit_sends on strih); obs#164: so
    // does everything after them, up to vstack v1.9.19's encode_load; obs#163: so does the slowest
    // frame's split before them (vstack#35), from slot_fills=, and v1.9.22's backlog words after
    // encode_load (vstack#121)
    let words = " slot_fills=0 enc_threads=7 slow_wait_ms=10.30 slow_coded_ms=102.00 slow_enc_cpu_ms=12.25 slow_send_minflt/majflt/nivcsw=1/0/2 slow_wholeproc_minflt/majflt/nivcsw=5/0/40 probe_us_avg/max=4.0/5.0 \
                 resend_requests=3 resent=17 resend_missed=1 resend_capped=2 resend_fails=4 \
                 pace_credit_sends=40 pace_restarts=2 pace_late_us_max=850.0 pace_train_bytes_max=65536 \
                 datagram=1472 jumbo=off jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0 \
                 rx_slices_lost=0 rx_bpp_cap=0 rx_late=0 encode_load=0.31 \
                 own_backlog_ms_max=41.3 own_backlogged=3 lateness_ms_avg=-0.37 (issue 1387)";
    assert!(
        lines[2].ends_with(words)
            && lines[2].starts_with("jxs-output 'camera-box JPEG XS program': fps=30.00 "),
        "obs#120: the window line ends with the sender's resend words: {}",
        lines[2]
    );
    assert!(
        lines[3].ends_with(words),
        "obs#120: a line without the words keeps the last ones: {}",
        lines[3]
    );
    let _ = fs::remove_dir_all(&dir);
}

/// obs#163 (vstack#117): OBS on strih-snv ran short of CPU for ~100 ms at a time, one frame coded for
/// 94-114 ms, and the program sender dropped the next one because its three pictures were in use.
/// The pinned sender holds as many pictures as whole frame intervals fit in `resend_hold_ms`, 3 to
/// 8 (800 ms = 8), so such a stall costs latency inside the receiver's reserve, not a frame.
#[test]
fn the_pinned_sender_holds_eight_pictures_for_an_800_ms_reserve() {
    let squash = |s: String| s.split_whitespace().collect::<String>();
    let send = vstack::read("jxs/link/src/jxs_send.rs");
    let most: usize = send
        .split("pub const MAX_FRAMES_IN_FLIGHT: usize = ")
        .nth(1)
        .expect("obs#163: the pinned vstack has no MAX_FRAMES_IN_FLIGHT (vstack#117 is not in)")
        .split(';')
        .next()
        .and_then(|n| n.trim().parse().ok())
        .expect(
            "obs#163: the pinned vstack's MAX_FRAMES_IN_FLIGHT is no plain number: read it here",
        );
    assert!(
        most >= 8,
        "obs#163: the pinned sender holds at most {most} pictures"
    );
    let options = squash(vstack::read("jxs/link/src/jxs_send/options.rs"));
    assert!(
        options.contains("letreserve_frames=(hold_msasu64*crate::jxs_link::JXS_FPS/1000)asusize;"),
        "obs#163: the pinned sender no longer counts the whole frame intervals in the reserve"
    );
    assert!(
        squash(vstack::read("jxs/send-ffi/src/lib.rs"))
            .contains(".with_resend(check_resend_hold_ms(c.resend_hold_ms)?,"),
        "obs#163: the pinned C ABI does not hand resend_hold_ms to the sender's options"
    );
    assert!(
        options.contains(
            "frames_in_flight:reserve_frames.clamp(super::FRAMES_IN_FLIGHT,super::MAX_FRAMES_IN_FLIGHT)"
        ),
        "obs#163: the pinned sender does not size its pictures from the receiver's reserve"
    );
    assert!(
        squash(vstack::read("jxs/link/src/jxs_send/handoff.rs"))
            .contains("JxsHandoff::unstarted_with(opts.frames_in_flight)"),
        "obs#163: the pinned sender's hand-off does not use the pictures its options allow"
    );
}

/// The settings reach the sender's config at the start (jxs-output.json keys, clamped).
#[test]
fn the_resend_settings_reach_the_sender_config() {
    let src = repo(SOURCE);
    let update = lift(&src, "static void jxs_output_update(");
    assert!(
        update
            .contains("cb_jxs_out_resend_hold_ms(obs_data_get_int(settings, PROP_RESEND_HOLD_MS))")
            && update
                .contains("cb_jxs_out_resend_cap(obs_data_get_int(settings, PROP_RESEND_CAP))"),
        "obs#120: jxs_output_update does not read resend_hold_ms / resend_cap"
    );
    assert!(
        src.contains("#define PROP_RESEND_HOLD_MS \"resend_hold_ms\"")
            && src.contains("#define PROP_RESEND_CAP \"resend_cap\""),
        "obs#120: the jxs-output.json keys are resend_hold_ms / resend_cap"
    );
    let start = lift(&src, "static bool jxs_output_start(");
    let set = start
        .find("cfg.resend_hold_ms = o->resend_hold_ms;")
        .and_then(|a| {
            start
                .find("cfg.resend_cap = o->resend_cap;")
                .map(|b| a.max(b))
        })
        .expect("obs#120: jxs_output_start does not put the resend settings into cfg");
    let open = start
        .find("cbjxs_send_open(&cfg")
        .expect("obs#120: no cbjxs_send_open in jxs_output_start");
    assert!(
        set < open,
        "obs#120: the resend settings must be in cfg before cbjxs_send_open"
    );
}
