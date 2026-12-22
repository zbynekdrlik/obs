//! obs#122 (camera-box#1569): the NDI Preview Output and the dedicated NDI filters
//! (interkom, MULTIVIEW, Grading) read their frame back from the GPU. They did
//! `gs_stage_texture` + an immediate `gs_stagesurface_map` of the same surface + the canvas
//! memcpy, all on the graphics thread: a sync readback that pushed strih-snv's program
//! render to 23 ms of 33 ms. `vendor/distroav/src/stage-ring.hpp` replaces it with a ring of
//! stagesurfaces and a copy worker.
//!
//! The gate runs the shipped ring, compiled with `-Wall -Wextra -Werror -pthread` against
//! stub gs_* / video_output_* functions that check every contract:
//! - a slot is mapped only 2 or more ticks after it was staged (never a sync readback);
//! - map / unmap / stage run on the graphics (main) thread, the copy on another thread;
//! - a busy worker makes `begin()` return false at once (the frame is skipped and counted),
//!   never wait;
//! - frames reach the video output in order, with their own pixels;
//! - `destroy()` frees every stagesurface and joins the worker.
//!
//! Both senders must use the ring and no longer map a stagesurface themselves.

use std::fs;
use std::path::Path;

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#122: read {rel}: {e}"))
}

const HARNESS: &str = r#"
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <thread>
#include <vector>

#define CB_STAGE_RING_STUBS 1
#define LOG_INFO 300
#define obs_log(level, ...) ((void)(level), printf(__VA_ARGS__), printf("\n"))

enum gs_color_format { GS_UNKNOWN, GS_BGRA };
struct gs_texture { uint8_t value; };
typedef struct gs_texture gs_texture_t;
struct gs_stage_surface {
	uint32_t w, h, linesize;
	std::vector<uint8_t> buf;
	uint64_t staged_tick;
	bool mapped;
};
typedef struct gs_stage_surface gs_stagesurf_t;
struct video_output { int unused; };
typedef struct video_output video_t;
struct video_frame {
	uint8_t *data[8];
	uint32_t linesize[8];
};

static std::thread::id main_id;
static uint64_t g_tick = 0;
static int created = 0, destroyed = 0;
static std::atomic<int> errors{0};
#define FAIL(...) (fprintf(stderr, __VA_ARGS__), fprintf(stderr, "\n"), errors++)

static uint64_t os_gettime_ns()
{
	return (uint64_t)std::chrono::duration_cast<std::chrono::nanoseconds>(
		std::chrono::steady_clock::now().time_since_epoch()).count();
}
static gs_stagesurf_t *gs_stagesurface_create(uint32_t w, uint32_t h, enum gs_color_format)
{
	created++;
	auto s = new gs_stage_surface();
	s->w = w; s->h = h; s->linesize = w * 4 + 64; /* a padded stride, unlike the frame's */
	s->buf.assign((size_t)s->linesize * h, 0);
	return s;
}
static void gs_stagesurface_destroy(gs_stagesurf_t *s)
{
	if (s->mapped) FAIL("destroy of a mapped surface");
	destroyed++;
	delete s;
}
static void gs_stage_texture(gs_stagesurf_t *s, gs_texture_t *t)
{
	if (std::this_thread::get_id() != main_id) FAIL("stage off the graphics thread");
	if (s->mapped) FAIL("stage into a mapped surface");
	for (uint32_t y = 0; y < s->h; y++)
		memset(&s->buf[(size_t)y * s->linesize], t->value, s->w * 4);
	s->staged_tick = g_tick;
}
static bool fail_map = false;
static bool gs_stagesurface_map(gs_stagesurf_t *s, uint8_t **data, uint32_t *linesize)
{
	if (std::this_thread::get_id() != main_id) FAIL("map off the graphics thread");
	if (fail_map)
		return false;
	if (g_tick - s->staged_tick < 2)
		FAIL("sync readback: map at tick %llu of a surface staged at tick %llu",
		     (unsigned long long)g_tick, (unsigned long long)s->staged_tick);
	s->mapped = true;
	*data = s->buf.data();
	*linesize = s->linesize;
	return true;
}
static void gs_stagesurface_unmap(gs_stagesurf_t *s)
{
	if (std::this_thread::get_id() != main_id) FAIL("unmap off the graphics thread");
	s->mapped = false;
}

/* the video output: a frame with a tight stride; the copy may be held to play a slow worker */
static std::atomic<bool> hold{false};
static std::atomic<int> in_copy{0};
static std::vector<uint8_t> frame_buf;
static std::vector<int> sent_values;
static std::atomic<int> sent_count{0};
static std::atomic<bool> queue_is_full{false};
static bool video_output_lock_frame(video_t *, struct video_frame *f, int, uint64_t)
{
	if (std::this_thread::get_id() == main_id) FAIL("copy on the graphics thread");
	if (queue_is_full.load())
		return false;
	in_copy++;
	while (hold.load()) std::this_thread::sleep_for(std::chrono::milliseconds(1));
	memset(f, 0, sizeof(*f));
	f->data[0] = frame_buf.data();
	f->linesize[0] = 8 * 4;
	return true;
}
static void video_output_unlock_frame(video_t *)
{
	/* every row must carry the staged value, none of the source's padding */
	uint8_t v = frame_buf[0];
	for (size_t i = 0; i < frame_buf.size(); i++)
		if (frame_buf[i] != v) { FAIL("frame byte %zu = %u, not %u", i, frame_buf[i], v); break; }
	sent_values.push_back(v);
	in_copy--;
	sent_count++;
}

#include "stage-ring.hpp"

static void wait_sent(int n)
{
	for (int i = 0; i < 2000 && sent_count.load() < n; i++)
		std::this_thread::sleep_for(std::chrono::milliseconds(1));
}

int main()
{
	main_id = std::this_thread::get_id();
	frame_buf.assign(8 * 4 * 4, 0);
	video_output out{0};

	/* the stride copy: one memcpy for equal strides, row by row otherwise */
	{
		uint8_t src[3 * 12], dst[3 * 8];
		for (int i = 0; i < 36; i++) src[i] = (uint8_t)i;
		cb_stage_ring_copy(dst, 8, src, 12, 3);
		for (int y = 0; y < 3; y++)
			for (int x = 0; x < 8; x++)
				if (dst[y * 8 + x] != src[y * 12 + x]) return 10;
		uint8_t dst2[36];
		cb_stage_ring_copy(dst2, 12, src, 12, 3);
		if (memcmp(dst2, src, 36) != 0) return 11;
	}

	{
		cb_stage_ring ring;
		ring.set_name("PVW");
		if (!ring.resize(8, 4, GS_BGRA)) return 20;
		if (created != CB_STAGE_RING_SLOTS) return 21;

		/* steady state: every tick stages; each frame goes out 2 ticks later, in order */
		gs_texture tex{0};
		for (int t = 1; t <= 10; t++) {
			g_tick = (uint64_t)t;
			if (!ring.begin(&out)) { fprintf(stderr, "tick %d: no free slot\n", t); return 22; }
			tex.value = (uint8_t)t;
			ring.stage(&tex, (uint64_t)t);
			wait_sent(t - 2);
		}
		wait_sent(8);
		if (sent_values.size() != 8) { fprintf(stderr, "sent %zu\n", sent_values.size()); return 23; }
		for (int i = 0; i < 8; i++)
			if (sent_values[i] != i + 1) { fprintf(stderr, "frame %d = %d\n", i, sent_values[i]); return 24; }
		if (ring.skipped_busy() != 0) return 25;

		/* a slow worker: begin() never waits; with no free slot the frame is skipped */
		hold = true;
		int skipped = 0;
		for (int t = 11; t <= 16; t++) {
			g_tick = (uint64_t)t;
			auto t0 = std::chrono::steady_clock::now();
			bool ok = ring.begin(&out);
			auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
				std::chrono::steady_clock::now() - t0).count();
			if (ms > 20) { fprintf(stderr, "begin waited %lld ms\n", (long long)ms); return 30; }
			if (ok) {
				tex.value = (uint8_t)t;
				ring.stage(&tex, (uint64_t)t);
			} else {
				skipped++;
			}
			/* let the worker reach the held copy before the next tick */
			for (int i = 0; i < 200 && in_copy.load() == 0; i++)
				std::this_thread::sleep_for(std::chrono::milliseconds(1));
		}
		if (skipped == 0 || ring.skipped_busy() != (uint64_t)skipped) {
			fprintf(stderr, "skipped=%d skipped_busy=%llu\n", skipped, (unsigned long long)ring.skipped_busy());
			return 31;
		}
		/* released: the next ticks reap the slot and stage again */
		hold = false;
		wait_sent(sent_count.load() + 1);
		std::this_thread::sleep_for(std::chrono::milliseconds(5));
		g_tick = 17;
		if (!ring.begin(&out)) return 32;
		tex.value = 17;
		ring.stage(&tex, 17);

		ring.destroy();
		if (destroyed != CB_STAGE_RING_SLOTS) return 34;
		for (int i = 0; i < CB_STAGE_RING_SLOTS; i++)
			if (ring.state(i) != cb_stage_ring::SLOT_FREE) return 35;

		/* sent frames stay in staging order (the worker is joined, so no race on the vector) */
		for (size_t i = 1; i < sent_values.size(); i++)
			if (sent_values[i] <= sent_values[i - 1]) { fprintf(stderr, "out of order at %zu\n", i); return 33; }
	}

	{
		cb_stage_ring ring;
		ring.set_name("MULTIVIEW");
		if (!ring.resize(8, 4, GS_BGRA)) return 50;
		gs_texture tex{0};
		auto tick = [&](int t) {
			g_tick = (uint64_t)t;
			bool ok = ring.begin(&out);
			if (ok) {
				tex.value = (uint8_t)t;
				ring.stage(&tex, (uint64_t)t);
			}
			return ok;
		};

		/* the video output has no free frame: counted, never retried */
		queue_is_full = true;
		for (int t = 101; t <= 103; t++)
			if (!tick(t)) return 51;
		for (int i = 0; i < 2000 && ring.queue_full() == 0; i++)
			std::this_thread::sleep_for(std::chrono::milliseconds(1));
		if (ring.queue_full() != 1) return 52;
		queue_is_full = false;

		/* a failed map frees the slot and is counted */
		fail_map = true;
		if (!tick(104)) return 53;
		fail_map = false;
		if (ring.map_fail() != 1) return 54;

		/* destroy while the worker holds a copy: it waits for the copy, then joins */
		hold = true;
		for (int t = 105; t <= 108 && in_copy.load() == 0; t++) {
			tick(t);
			for (int i = 0; i < 200 && in_copy.load() == 0; i++)
				std::this_thread::sleep_for(std::chrono::milliseconds(1));
		}
		if (in_copy.load() == 0) return 55;
		const int before = sent_count.load();
		std::thread release([] {
			std::this_thread::sleep_for(std::chrono::milliseconds(60));
			hold = false;
		});
		auto t0 = std::chrono::steady_clock::now();
		ring.destroy();
		auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
			std::chrono::steady_clock::now() - t0).count();
		release.join();
		if (ms < 40) { fprintf(stderr, "destroy returned after %lld ms, before the copy\n", (long long)ms); return 56; }
		if (sent_count.load() != before + 1) return 57;
		if (destroyed != 2 * CB_STAGE_RING_SLOTS) return 58;
	}
	if (errors.load()) return 40;
	printf("ok sent=%zu\n", sent_values.size());
	return 0;
}
"#;

#[test]
fn the_ring_never_reads_back_synchronously_and_never_waits_for_its_worker() {
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("ndi_stage_ring_122_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    fs::write(&harness, HARNESS).expect("write the harness");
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
        .unwrap_or_else(|e| panic!("obs#122: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#122: stage-ring.hpp does not build against the stubs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#122: the harness did not run");
    assert!(
        run.status.success(),
        "obs#122: the ring broke a contract (exit {:?}):\n{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Both low-priority senders read back through the ring, ask it before they render, and no
/// longer map a stagesurface on the graphics thread themselves.
#[test]
fn the_preview_output_and_the_ndi_filter_use_the_ring() {
    for (file, begin, render) in [
        (
            "vendor/distroav/src/preview-output.cpp",
            "if (!preview_ring.begin(ctx->video_queue))",
            "gs_texrender_begin(ctx->texrender",
        ),
        (
            "vendor/distroav/src/ndi-filter.cpp",
            "if (!f->ring->begin(ndi_filter_sink(f)))",
            "gs_texrender_begin(f->texrender",
        ),
    ] {
        let src = repo(file);
        let inc = src
            .find("#include \"stage-ring.hpp\"")
            .unwrap_or_else(|| panic!("obs#122: {file} does not include stage-ring.hpp"));
        // the include must not sit under a platform #if (the Windows build needs it too)
        let depth: i32 = src[..inc]
            .lines()
            .map(|l| {
                let l = l.trim_start();
                if l.starts_with("#if") {
                    1
                } else if l.starts_with("#endif") {
                    -1
                } else {
                    0
                }
            })
            .sum();
        assert_eq!(
            depth, 0,
            "obs#122: {file} includes stage-ring.hpp inside an #if block"
        );
        for banned in [
            "gs_stagesurface_map(",
            "gs_stage_texture(",
            "gs_stagesurface_create(",
        ] {
            assert!(
                !src.contains(banned),
                "obs#122: {file} still calls `{banned}` itself (a readback on the graphics thread)"
            );
        }
        let b = src
            .find(begin)
            .unwrap_or_else(|| panic!("obs#122: {file} never asks the ring `{begin}`"));
        let r = src
            .find(render)
            .unwrap_or_else(|| panic!("obs#122: no `{render}` in {file}"));
        assert!(
            b < r,
            "obs#122: {file} must ask the ring for a free slot before it renders (a skipped tick skips the render too)"
        );
    }
    // obs#163: the filter's worker sends from the mapped buffer, so the ring is drained before
    // the size its send reads changes, and destroyed before the sender it calls.
    let filter = repo("vendor/distroav/src/ndi-filter.cpp");
    for (func, ring_call, after) in [
        (
            "void ndi_filter_destroy(void *data)",
            "f->ring->destroy();",
            "ndi_sender_destroy(f);",
        ),
        (
            "static void ndi_filter_aux_render_held(",
            "f->ring->resize(",
            "f->known_width = width;",
        ),
    ] {
        let body = &filter[filter
            .find(func)
            .unwrap_or_else(|| panic!("obs#122: no `{func}` in ndi-filter.cpp"))..];
        let body = &body[..body.find("\n}\n").expect("obs#122: function end")];
        let ring_at = body
            .find(ring_call)
            .unwrap_or_else(|| panic!("obs#122: `{func}` never calls `{ring_call}`"));
        let after_at = body
            .find(after)
            .unwrap_or_else(|| panic!("obs#122: `{func}` has no `{after}`"));
        assert!(
            ring_at < after_at,
            "obs#122: `{func}` must call `{ring_call}` before `{after}` (the worker sends with it)"
        );
    }
    let preview = repo("vendor/distroav/src/preview-output.cpp");
    let stop = &preview[preview
        .find("void preview_output_stop()")
        .expect("obs#122: no preview_output_stop")..];
    let destroy = stop
        .find("preview_ring.destroy();")
        .expect("obs#122: preview_output_stop never destroys the ring");
    let close = stop
        .find("video_output_close(context.video_queue)")
        .expect("obs#122: preview_output_stop never closes the queue");
    let unhook = stop
        .find("obs_remove_main_render_callback(render_preview_source")
        .expect("obs#122: preview_output_stop never removes the render callback");
    assert!(
        unhook < destroy && destroy < close,
        "obs#122: stop must remove the render callback, then destroy the ring (its worker copies into the queue), then close the queue"
    );
}
