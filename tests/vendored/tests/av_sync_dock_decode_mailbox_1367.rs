//! Issue 1367 — the A/V-sync dock's per-frame video decode must never run on libobs's
//! video-output thread.
//!
//! Live 26.9.2026 on the resolume cg OBS (build afd7cc184): `st_raw_video` in
//! `vendor/av-sync-dock/src/sync-test-output.cpp` ran the camera-box top-band gather + up to two
//! quirc passes (and norihiro's whole-frame quirc + marker search outside camera-box mode)
//! synchronously in the `raw_video` callback, which libobs calls on its ONE video-output thread.
//! With QR content on screen OBS skipped 28 % of output frames for every raw output on the box
//! (the cg-obs NDI output fell to 16-18.7 fps); stopping `sync-test-output` restored 30.0 fps.
//!
//! The fix (design 5846477682, Approach 1): `st_raw_video` only copies what the decoders read into
//! a two-buffer latest-pending mailbox (`camera-box-decode-mailbox.hpp`) and a worker thread runs
//! the unchanged decoders on the copy, with the frame's own timestamp.
//!
//! Two gates here. `mailbox_policy_selftest_passes` compiles and runs the dependency-free g++
//! self-test (`vendor/av-sync-dock/test/decode-mailbox-selftest.cpp`): a 50 ms fake decode never
//! blocks the producer (publish p95 under 2 ms, none reaching 15 ms), the latest frame wins,
//! dropped frames are counted, and
//! stop/destroy join an in-flight decode.
//!
//! The source-anchor checks prove the output (`sync-test-output*.cpp`) is WIRED to it: the callback
//! only publishes, the worker starts on output start and is stopped on stop/destroy, and the diag
//! line reports `decode_dropped`. The dock compiles ONLY on the Windows runner, so these are ALSO
//! mirrored by the pwsh step "Assert dock decode runs off the video-output thread" in BOTH
//! windows-genlock workflows (`.claude/rules/av-sync-dock-anchor-refactor-safety.md`).

use std::path::PathBuf;
use std::process::Command;

#[path = "support/cpp_source.rs"]
mod cpp_source;
use cpp_source::{squish, strip_cpp_comments, unique_body_of};
#[allow(dead_code)]
#[path = "support/av_sync_dock_output.rs"]
mod av_sync_dock_output;

const DOCK_OUTPUT: &str = av_sync_dock_output::LABEL;

fn manifest(rel: &str) -> PathBuf {
    [concat!(env!("CARGO_MANIFEST_DIR"), "/../.."), rel]
        .iter()
        .collect()
}

/// The comment-stripped, whitespace-squished source of every output file (issue 1386).
fn code() -> String {
    squish(&strip_cpp_comments(&av_sync_dock_output::source()))
}

#[test]
fn mailbox_policy_selftest_passes() {
    let src = manifest("vendor/av-sync-dock/test/decode-mailbox-selftest.cpp");
    assert!(
        src.exists(),
        "the mailbox self-test must exist: {}",
        src.display()
    );
    let out_bin = std::env::temp_dir().join(format!(
        "decode-mailbox-selftest-{}-{}",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    ));
    let compile = Command::new("g++")
        .args([
            "-std=c++11",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pthread",
        ])
        .arg(&src)
        .arg("-o")
        .arg(&out_bin)
        .output()
        .expect(
            "spawn g++ (install build-essential) — the mailbox self-test needs a C++11 compiler",
        );
    assert!(
        compile.status.success(),
        "camera-box-decode-mailbox.hpp + its self-test must compile clean \
         (-std=c++11 -Wall -Wextra -Werror -pthread):\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&out_bin)
        .output()
        .expect("run the compiled decode-mailbox self-test");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let _ = std::fs::remove_file(&out_bin);
    assert!(
        run.status.success() && stdout.contains("ALL PASS"),
        "issue 1367: the decode mailbox must keep the video thread free of the decode (a 50 ms \
         decode never blocks the producer: publish p95 < 2 ms, none >= 15 ms), let the latest \
         frame win and count drops. \
         Output:\n{stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn raw_video_callback_only_publishes_the_copy() {
    let src = code();
    assert!(
        src.contains("#include \"camera-box-decode-mailbox.hpp\""),
        "issue 1367: {DOCK_OUTPUT} must include camera-box-decode-mailbox.hpp"
    );
    assert!(
        src.contains("camerabox::CbDecodeMailbox<st_video_decode_job> cb_decode_mailbox;"),
        "issue 1367: the output must own the decode mailbox"
    );
    assert!(
        src.contains("#include \"camera-box-frame-copy.hpp\""),
        "issue 1367: the frame copies must come from the self-tested camera-box-frame-copy.hpp"
    );
    let body = unique_body_of(
        &src,
        "void st_raw_video(void *data, struct video_data *frame)",
    );
    assert!(
        body.contains("st->cb_decode_mailbox.publish("),
        "issue 1367: st_raw_video must hand the frame copy to the decode worker"
    );
    assert!(
        body.contains("job.timestamp = frame->timestamp;"),
        "issue 1367: the job must carry the frame's own timestamp"
    );
    assert!(
        body.contains(
            "camerabox::cb_atomic_max_u64(st->cb_publish_max_ns, os_gettime_ns() - publish_start_ns);"
        ),
        "issue 1367: st_raw_video must record its own cost for the diag line's publish_max_us"
    );
    for banned in [
        "st_raw_video_camera_box_decode(",
        "st_raw_video_qrcode_decode(",
        "st_raw_video_find_marker(",
        "st_video_decode_job_run(",
        "video_marker_found(",
        "cb_video_qr_record(",
        "quirc_",
        "signal_handler_signal(",
    ] {
        assert!(
            !body.contains(banned),
            "issue 1367: st_raw_video (libobs's video-output thread) must not run `{banned}` — \
             a decode there makes OBS skip output frames for every raw output on the box"
        );
    }
}

#[test]
fn worker_runs_the_unchanged_decoders_on_the_copy() {
    let src = code();
    let body = unique_body_of(
        &src,
        "void st_video_decode_job_run(struct sync_test_output *st, st_video_decode_job &job)",
    );
    for call in [
        "st_raw_video_camera_box_decode(st, job.band.data(), job.timestamp)",
        "st_raw_video_qrcode_decode(st, job.grid.data(), job.timestamp)",
        "st_raw_video_find_marker(st, job)",
    ] {
        assert!(
            body.contains(call),
            "issue 1367: the decode worker must run `{call}` on the copied frame with its own \
             timestamp"
        );
    }
}

#[test]
fn worker_lifecycle_follows_the_output() {
    let src = code();
    let start = unique_body_of(&src, "static bool st_start(void *data)");
    let restop_at = start
        .find("st->cb_decode_mailbox.stop();")
        .expect("issue 1367: st_start must first stop a worker left from a previous start");
    let resize_at = start
        .find("quirc_resize(")
        .expect("st_start resizes the quirc context");
    assert!(
        restop_at < resize_at,
        "issue 1367: no worker may be running while st_start rewrites the state it decodes with"
    );
    assert!(
        start.contains("st_decode_worker_thread_setup)"),
        "issue 1367: the worker thread must be named"
    );
    let start_at = start
        .find("st->cb_decode_mailbox.start(")
        .expect("issue 1367: st_start must start the decode worker");
    let capture_at = start
        .find("obs_output_begin_data_capture(")
        .expect("st_start begins data capture");
    assert!(
        start_at < capture_at,
        "issue 1367: the decode worker must be running before the video callbacks start"
    );
    // issue 1381: both decode jobs' copy buffers are sized AND written on the starting thread --
    // after quirc_resize (the grid size is set right after it), before the worker starts -- so
    // st_raw_video's first frame into each slot neither allocates nor first-touches a page there.
    let prepare_at = start
        .find(
            "st->cb_decode_mailbox.prepare_slots( [st](st_video_decode_job &job) { \
             st_video_decode_job_prepare(st, job); })",
        )
        .expect("issue 1381: st_start must pre-fault both decode jobs through prepare_slots");
    assert!(
        resize_at < prepare_at && prepare_at < start_at,
        "issue 1381: prepare_slots must run after the geometry is set and before the worker starts"
    );
    // The pre-fault sizes come from the SAME helpers the per-frame fills use. The top band's plan
    // is derived ONCE, in st_cb_top_band_rows: the bytes helper, the fill's buffer size and the
    // rows it copies all come from it (a copy of more rows than the buffer holds overruns it).
    let prepare = unique_body_of(
        &src,
        "void st_video_decode_job_prepare(const struct sync_test_output *st, st_video_decode_job &job)",
    );
    for need in [
        "job.band.assign(st_cb_top_band_bytes(st), 0);",
        "job.grid.assign(st_norihiro_grid_bytes(st), 0);",
    ] {
        assert!(
            prepare.contains(need),
            "issue 1381: st_video_decode_job_prepare no longer has `{need}`"
        );
    }
    let rows_helper = unique_body_of(
        &src,
        "static uint32_t st_cb_top_band_rows(const struct sync_test_output *st)",
    );
    for need in [
        "const camerabox::CbTopBandPlan plan = \
         camerabox::cb_top_band_decode_plan(st->video_width, st->video_height);",
        "return plan.band_h;",
    ] {
        assert!(
            rows_helper.contains(need),
            "issue 1381: st_cb_top_band_rows must be the output geometry's plan rows: `{need}`"
        );
    }
    assert!(
        unique_body_of(
            &src,
            "static size_t st_cb_top_band_bytes(const struct sync_test_output *st)"
        )
        .contains("return (size_t)st->video_width * st_cb_top_band_rows(st);"),
        "issue 1381: the top band's byte size must be video_width x st_cb_top_band_rows"
    );
    let band_fill: &[&str] = &[
        "const uint32_t rows = st_cb_top_band_rows(st);",
        "const size_t need = st_cb_top_band_bytes(st);",
        "camerabox::cb_copy_top_band(st_plane_view(st, frame), st->video_width, rows, dst.data());",
    ];
    let grid_fill: &[&str] = &["const size_t need = st_norihiro_grid_bytes(st);"];
    for (sig, needs) in [
        (
            "static void st_cb_gather_top_band(const struct sync_test_output *st, \
             const struct video_data *frame, std::vector<uint8_t> &dst)",
            band_fill,
        ),
        (
            "static void st_norihiro_gather_grid(const struct sync_test_output *st, \
             const struct video_data *frame, std::vector<uint8_t> &dst)",
            grid_fill,
        ),
    ] {
        let body = unique_body_of(&src, sig);
        for need in needs {
            assert!(
                body.contains(need),
                "issue 1381: the per-frame fill must size and copy with the helpers the pre-fault \
                 uses: `{need}`"
            );
        }
        assert!(
            !body.contains("cb_top_band_decode_plan("),
            "issue 1381: a per-frame fill must derive no top-band plan of its own"
        );
    }
    // Review round 4: the decode worker reads the SAME row count, and only from a band that holds
    // every byte it reads (the grid decode is guarded the same way).
    let decoder = unique_body_of(
        &src,
        "static bool st_raw_video_camera_box_decode(struct sync_test_output *st, \
         const uint8_t *src, uint64_t timestamp)",
    );
    for need in [
        "const uint32_t rows = st_cb_top_band_rows(st);",
        "camerabox::cb_box_downscale_luma(src, st->video_width, rows, qbuf, (uint32_t)w, (uint32_t)h);",
    ] {
        assert!(
            decoder.contains(need),
            "issue 1381: the top-band decoder must read the shared row count: `{need}`"
        );
    }
    assert!(
        !decoder.contains("plan.band_h"),
        "issue 1381: the top-band decoder must not read rows from a plan of its own"
    );
    let job_run = unique_body_of(
        &src,
        "void st_video_decode_job_run(struct sync_test_output *st, st_video_decode_job &job)",
    );
    assert!(
        job_run.contains(
            "if (job.band.size() >= st_cb_top_band_bytes(st)) \
             st_raw_video_camera_box_decode(st, job.band.data(), job.timestamp);"
        ),
        "issue 1381: the worker must decode only a band holding every byte the decoder reads"
    );

    let stop = unique_body_of(&src, "static void st_stop(void *data, uint64_t)");
    assert!(
        stop.contains("obs_output_end_data_capture(st->context); st->cb_decode_mailbox.stop();"),
        "issue 1367: st_stop must stop + join the decode worker after ending data capture"
    );

    let destroy = unique_body_of(&src, "static void st_destroy(void *data)");
    let stop_at = destroy
        .find("st->cb_decode_mailbox.stop();")
        .expect("issue 1367: st_destroy must stop + join the decode worker");
    let delete_at = destroy
        .find("delete st;")
        .expect("st_destroy deletes the output");
    assert!(
        stop_at < delete_at,
        "issue 1367: the worker must be joined before the output (its quirc contexts) is freed"
    );

    let dtor = unique_body_of(&src, "~sync_test_output()");
    let dstop = dtor
        .find("cb_decode_mailbox.stop();")
        .expect("issue 1367: ~sync_test_output must join the worker first");
    let dquirc = dtor
        .find("quirc_destroy(")
        .expect("the destructor frees quirc");
    assert!(
        dstop < dquirc,
        "issue 1367: the worker must be joined before quirc_destroy frees what it decodes with"
    );
}

/// Review round 2: the worker must NOT run below normal priority. The video-output thread takes
/// `st->mutex` and the mailbox lock every frame, and the worker holds both briefly; on Windows a
/// `std::mutex` (SRW lock) has no priority inheritance, so a starved below-normal worker preempted
/// inside one of those sections would stall the video thread -- the stall this issue removes.
#[test]
fn worker_is_not_lowered_below_normal_priority() {
    let src = code();
    for banned in [
        "SetThreadPriority(",
        "THREAD_PRIORITY_BELOW_NORMAL",
        "setpriority(",
    ] {
        assert!(
            !src.contains(banned),
            "issue 1367: `{banned}` -- a lowered decode worker can priority-invert onto the \
             video-output thread through the shared locks"
        );
    }
}

#[test]
fn diag_line_reports_dropped_decodes() {
    let src = code();
    assert!(
        src.contains(
            "ring_hit=%llu ring_miss=%llu locked=%s state=%s decode_dropped=%llu publish_max_us=%llu"
        ),
        "issue 1367: the dock diag line must append decode_dropped=%llu publish_max_us=%llu \
         (existing tokens unchanged)"
    );
    assert!(
        src.contains("st->cb_publish_max_ns.exchange(0) / 1000"),
        "issue 1367: publish_max_us must be the per-window max of st_raw_video's own cost"
    );
    assert!(
        src.contains("st->cb_decode_mailbox.dropped()"),
        "issue 1367: decode_dropped must be the mailbox's own dropped-frame counter"
    );
}

/// obs#163: with no QR in the picture both passes run on every frame. The second one binarizes the
/// band the first one downscaled; it does not downscale the full-size band again (the largest part
/// of the decode worker's CPU on strih-snv, 22.12.2026).
#[test]
fn the_otsu_pass_reuses_the_downscaled_band_163() {
    let src = code();
    let decoder = unique_body_of(
        &src,
        "static bool st_raw_video_camera_box_decode(struct sync_test_output *st, \
         const uint8_t *src, uint64_t timestamp)",
    );
    assert_eq!(decoder.matches("cb_box_downscale_luma(").count(), 1);
    let first = decoder
        .find("if (pass == 0) { camerabox::cb_box_downscale_luma(")
        .expect("obs#163: only the first pass downscales");
    let keep = decoder
        .find("st->cb_small.assign(qbuf, qbuf + small);")
        .expect("obs#163: the first pass keeps its downscaled band");
    let reuse = decoder
        .find("memcpy(qbuf, st->cb_small.data(), small);")
        .expect("obs#163: the second pass takes it back");
    let otsu = decoder
        .find("camerabox::cb_binarize_otsu(qbuf, small);")
        .expect("obs#163: and binarizes it");
    let end = decoder.find("quirc_end(st->cb_qr);").expect("quirc_end");
    assert!(first < keep && keep < reuse && reuse < otsu && otsu < end);
}
