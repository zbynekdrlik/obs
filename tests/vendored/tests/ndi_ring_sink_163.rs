//! obs#163: Grading and interkom (`ndi_filter`) send from the mapped readback buffer.
//!
//! `cb_stage_ring`'s worker copied every 1080p BGRA frame (8.3 MB) into a `video_output` frame,
//! and that output's thread then sent it synchronously. On strih-snv (22.12.2026) the readback
//! copies of three senders took about 60 % of one CPU on a box whose memory is the bottleneck.
//! `send_send_video_v2` has read the frame when it returns, so the worker can send it itself.
//!
//! The gate runs the shipped ring against the stubs of `ndi_stage_ring_122.rs` with a sink, and
//! pins that `ndi_filter` uses one and has no `video_output` left. The preview output keeps the
//! copy: its `ndi_output` sends asynchronously and libndi reads the frame after the call returns.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#163: read {rel}: {e}"))
}

/// The stubs of the obs#122 harness: everything up to its include of the ring.
fn stubs() -> String {
    let src = repo("tests/vendored/tests/ndi_stage_ring_122.rs");
    let start = "const HARNESS: &str = r#\"";
    let from = src.find(start).expect("obs#163: the obs#122 harness") + start.len();
    let to = src[from..]
        .find("#include \"stage-ring.hpp\"")
        .expect("obs#163: its include of the ring");
    src[from..from + to].to_string()
}

const MAIN: &str = r#"
/* count the mapped surfaces: the worker reads the count, never the ring's slots */
static std::atomic<int> mapped_now{0};
static bool counted_map(gs_stagesurf_t *s, uint8_t **data, uint32_t *linesize)
{
	if (!gs_stagesurface_map(s, data, linesize)) return false;
	mapped_now++;
	return true;
}
static void counted_unmap(gs_stagesurf_t *s)
{
	mapped_now--;
	gs_stagesurface_unmap(s);
}
#define gs_stagesurface_map counted_map
#define gs_stagesurface_unmap counted_unmap
#include "stage-ring.hpp"

struct seen { const uint8_t *data; uint32_t linesize; uint64_t ts; uint8_t value; };
static std::vector<seen> got;
static std::atomic<int> got_n{0};
static std::atomic<bool> hold_send{false};
static std::atomic<int> in_send{0};
static int param_seen = 0;

static void sink_send(void *param, const uint8_t *data, uint32_t linesize, uint64_t ts)
{
	if (std::this_thread::get_id() == main_id) FAIL("send on the graphics thread");
	param_seen = *(int *)param;
	in_send++;
	while (hold_send.load()) std::this_thread::sleep_for(std::chrono::milliseconds(1));
	/* the buffer stays mapped for the whole send */
	if (mapped_now.load() != 1) FAIL("%d mapped slots during the send", mapped_now.load());
	for (uint32_t y = 0; y < 4; y++)
		for (uint32_t x = 0; x < 32; x++)
			if (data[y * linesize + x] != data[0]) { FAIL("mixed pixels"); return; }
	got.push_back({data, linesize, ts, data[0]});
	in_send--;
	got_n++;
}
/* until the worker handed the slot back, not only until the send ran */
static void wait_got(cb_stage_ring &ring, int n)
{
	for (int i = 0; i < 2000 && (got_n.load() < n || ring.worker_busy()); i++)
		std::this_thread::sleep_for(std::chrono::milliseconds(1));
}

int main()
{
	main_id = std::this_thread::get_id();
	frame_buf.assign(8 * 4 * 4, 0);
	int param = 7;
	cb_stage_sink sink;
	sink.send = sink_send;
	sink.param = &param;

	cb_stage_ring ring;
	ring.set_name("Grading");
	if (!ring.resize(8, 4, GS_BGRA)) return 20;
	gs_texture tex{0};
	for (int t = 1; t <= 10; t++) {
		g_tick = (uint64_t)t;
		if (!ring.begin(sink)) return 22;
		tex.value = (uint8_t)t;
		ring.stage(&tex, (uint64_t)t * 100);
		wait_got(ring, t - 2);
	}
	wait_got(ring, 8);
	/* every frame once, in order, with its own stamp, and straight from the mapped surface: the
	   surface's padded stride, no copy into a video_output frame */
	if (got.size() != 8) { fprintf(stderr, "got %zu\n", got.size()); return 23; }
	for (int i = 0; i < 8; i++) {
		if (got[i].value != i + 1 || got[i].ts != (uint64_t)(i + 1) * 100) return 24;
		if (got[i].linesize != 8 * 4 + 64) { fprintf(stderr, "linesize %u\n", got[i].linesize); return 25; }
	}
	if (param_seen != 7) return 26;
	if (sent_count.load() != 0) { fprintf(stderr, "a frame went through video_output\n"); return 27; }
	if (ring.sent() != 8 || ring.queue_full() != 0) return 28;

	/* a slow send skips frames of this sender; begin() never waits */
	hold_send = true;
	int skipped = 0;
	for (int t = 11; t <= 16; t++) {
		g_tick = (uint64_t)t;
		auto t0 = std::chrono::steady_clock::now();
		bool ok = ring.begin(sink);
		auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
			std::chrono::steady_clock::now() - t0).count();
		if (ms > 20) return 30;
		if (ok) { tex.value = (uint8_t)t; ring.stage(&tex, (uint64_t)t * 100); }
		else skipped++;
		for (int i = 0; i < 200 && in_send.load() == 0; i++)
			std::this_thread::sleep_for(std::chrono::milliseconds(1));
	}
	if (skipped == 0 || ring.skipped_busy() != (uint64_t)skipped) return 31;

	/* a drain (resize, destroy) waits for the send: the buffer must not go away under it */
	std::thread release([] {
		std::this_thread::sleep_for(std::chrono::milliseconds(60));
		hold_send = false;
	});
	auto t0 = std::chrono::steady_clock::now();
	ring.destroy();
	auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
		std::chrono::steady_clock::now() - t0).count();
	release.join();
	if (ms < 40) return 32;
	if (in_send.load() != 0 || destroyed != CB_STAGE_RING_SLOTS) return 33;

	/* no sink: nothing is mapped or sent */
	cb_stage_ring idle;
	if (!idle.resize(8, 4, GS_BGRA)) return 34;
	const int before = got_n.load(), copied = sent_count.load();
	for (int t = 20; t < 23; t++) {
		g_tick = (uint64_t)t;
		if (idle.begin(cb_stage_sink())) idle.stage(&tex, 1);
		if (mapped_now.load() != 0) return 35;
	}
	idle.destroy();
	if (got_n.load() != before || sent_count.load() != copied) return 36;
	if (errors.load()) return 40;
	return 0;
}
"#;

#[test]
fn the_worker_sends_straight_from_the_mapped_buffer_163() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("ndi_ring_sink_163_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(&harness, stubs() + MAIN).expect("write the harness");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let out = std::process::Command::new(&cxx)
        .args([
            "-std=gnu++17",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Werror",
            "-O1",
            "-pthread",
        ])
        .arg("-I")
        .arg(root().join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#163: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#163: the sink harness does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#163: the harness did not run");
    assert!(
        run.status.success(),
        "obs#163: the ring broke a contract (exit {:?}):\n{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_ndi_filter_has_no_video_output_and_sends_synchronously_163() {
    let filter = repo("vendor/distroav/src/ndi-filter.cpp");
    for gone in ["video_output_open(", "video_output_connect(", "video_t *"] {
        assert!(
            !filter.contains(gone),
            "obs#163: ndi-filter.cpp still has `{gone}`: a second thread and a copy per frame"
        );
    }
    // The buffer is unmapped once the send returned, so the send must not keep the pointer.
    assert!(filter.contains("ndiLib->send_send_video_v2(f->ndi_sender, &video_frame);"));
    assert!(
        !filter.contains("send_send_video_async_v2"),
        "obs#163: an asynchronous send would read the buffer after the ring unmapped it"
    );
    // The asynchronous sender keeps its copy.
    let preview = repo("vendor/distroav/src/preview-output.cpp");
    assert!(preview.contains("preview_ring.begin(ctx->video_queue)"));
}
