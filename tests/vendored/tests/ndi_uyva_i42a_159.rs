//! obs#159 (strih-pp, vstack#98): the hidden CG-obs NDI source (an alpha sender) cost the JPEG XS
//! decoders their CPU, because the receiver asked the NDI SDK for `UYVY_BGRA`. The SDK then
//! converted every frame of an alpha sender to BGRA (8.3 MB at 1080p), and OBS copied it twice
//! more. The receiver now asks for `fastest`, so a sender's native UYVA arrives unconverted. It is
//! split into OBS's existing I42A by `vendor/distroav/src/ndi-uyva.h`: Y, U and V deinterleaved
//! into a scratch buffer, and the alpha plane passed by pointer.
//!
//! The first test compiles the shipped helper with `-Wall -Wextra -Werror` and checks every plane
//! byte for an even width, an odd width and a padded stride, plus the refused arguments. The
//! second test pins the receiver's use of it.

use std::fs;
use std::path::Path;

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#159: read {rel}: {e}"))
}

const HARNESS: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "ndi-uyva.h"

static int errors = 0;
#define CHECK(c, ...) do { if (!(c)) { fprintf(stderr, __VA_ARGS__); fprintf(stderr, "\n"); errors++; } } while (0)

/* sample values that differ per plane, row and column */
static uint8_t U_(uint32_t r, uint32_t c) { return (uint8_t)(1 + r * 7 + c * 3); }
static uint8_t V_(uint32_t r, uint32_t c) { return (uint8_t)(101 + r * 5 + c * 11); }
static uint8_t Y_(uint32_t r, uint32_t x) { return (uint8_t)(17 + r * 13 + x * 2); }
static uint8_t A_(uint32_t r, uint32_t x) { return (uint8_t)(200 + r * 3 + x); }

static void run(uint32_t w, uint32_t h, uint32_t pad)
{
	const uint32_t cw = cb_ndi_uyva_chroma_width(w);
	const uint32_t stride = 4 * cw + pad;
	const uint32_t astride = stride / 2; /* the NDI SDK: the alpha stride is stride / 2 */
	const size_t total = (size_t)stride * h + (size_t)astride * h;
	uint8_t *src = malloc(total);
	memset(src, 0xEE, total); /* the stride padding must never be read into a plane */
	for (uint32_t r = 0; r < h; r++) {
		uint8_t *s = src + (size_t)r * stride;
		for (uint32_t c = 0; c < cw; c++) {
			s[4 * c + 0] = U_(r, c);
			s[4 * c + 1] = Y_(r, 2 * c);
			s[4 * c + 2] = V_(r, c);
			s[4 * c + 3] = (2 * c + 1 < w) ? Y_(r, 2 * c + 1) : 0xEE;
		}
		for (uint32_t x = 0; x < w; x++)
			src[(size_t)stride * h + (size_t)r * astride + x] = A_(r, x);
	}

	const size_t need = cb_ndi_uyva_scratch_size(w, h);
	CHECK(need == (size_t)w * h + 2 * (size_t)cw * h, "%ux%u: scratch size %zu", w, h, need);
	uint8_t *scratch = malloc(need + 16);
	memset(scratch, 0x55, need + 16);
	struct cb_ndi_i42a_planes p;
	memset(&p, 0, sizeof p);
	CHECK(cb_ndi_uyva_to_i42a(src, stride, w, h, scratch, &p) == 0, "%ux%u pad %u: refused", w, h, pad);

	CHECK(p.linesize[0] == w && p.linesize[1] == cw && p.linesize[2] == cw && p.linesize[3] == astride,
	      "%ux%u: linesizes %u %u %u %u", w, h, p.linesize[0], p.linesize[1], p.linesize[2], p.linesize[3]);
	CHECK(p.data[0] == scratch, "%ux%u: Y not at the scratch start", w, h);
	CHECK(p.data[3] == src + (size_t)stride * h, "%ux%u: A is not the frame's own alpha plane", w, h);
	for (uint32_t r = 0; r < h; r++) {
		for (uint32_t x = 0; x < w; x++) {
			CHECK(p.data[0][(size_t)r * w + x] == Y_(r, x), "%ux%u: Y[%u][%u]", w, h, r, x);
			CHECK(p.data[3][(size_t)r * astride + x] == A_(r, x), "%ux%u: A[%u][%u]", w, h, r, x);
		}
		for (uint32_t c = 0; c < cw; c++) {
			CHECK(p.data[1][(size_t)r * cw + c] == U_(r, c), "%ux%u: U[%u][%u]", w, h, r, c);
			CHECK(p.data[2][(size_t)r * cw + c] == V_(r, c), "%ux%u: V[%u][%u]", w, h, r, c);
		}
	}
	for (size_t i = need; i < need + 16; i++)
		CHECK(scratch[i] == 0x55, "%ux%u: wrote past the scratch size at %zu", w, h, i);
	free(scratch);
	free(src);
}

int main(void)
{
	run(8, 4, 0);
	run(1920, 3, 0);
	run(7, 5, 12); /* odd width + a padded stride (the alpha rows padded by half of it) */
	run(16, 3, 64);
	run(1, 2, 0);

	/* I420 / NV12 in one NDI buffer: chroma right after the luma, every plane set */
	{
		uint8_t frame[4096];
		struct cb_ndi_i42a_planes q;
		memset(&q, 0xAB, sizeof q);
		cb_ndi_yuv420_planes(frame, 40, 5, 0, &q); /* I420, odd height, padded stride */
		CHECK(q.data[0] == frame && q.linesize[0] == 40, "I420 Y");
		CHECK(q.data[1] == frame + 40 * 5 && q.linesize[1] == 20, "I420 U");
		CHECK(q.data[2] == frame + 40 * 5 + 20 * 3 && q.linesize[2] == 20, "I420 V after U's (h+1)/2 rows");
		CHECK(q.data[3] == NULL && q.linesize[3] == 0, "I420 plane 3 not cleared");
		memset(&q, 0xAB, sizeof q);
		cb_ndi_yuv420_planes(frame, 40, 5, 1, &q); /* NV12 */
		CHECK(q.data[0] == frame && q.linesize[0] == 40, "NV12 Y");
		CHECK(q.data[1] == frame + 40 * 5 && q.linesize[1] == 40, "NV12 UV");
		CHECK(q.data[2] == NULL && q.linesize[2] == 0 && q.data[3] == NULL && q.linesize[3] == 0,
		      "NV12 planes 2/3 not cleared");
	}

	uint8_t buf[64] = {0}, scratch[64];
	struct cb_ndi_i42a_planes p;
	CHECK(cb_ndi_uyva_to_i42a(NULL, 16, 4, 2, scratch, &p) == -1, "a NULL frame was accepted");
	CHECK(cb_ndi_uyva_to_i42a(buf, 16, 4, 2, NULL, &p) == -1, "a NULL scratch was accepted");
	CHECK(cb_ndi_uyva_to_i42a(buf, 16, 4, 2, scratch, NULL) == -1, "a NULL out was accepted");
	CHECK(cb_ndi_uyva_to_i42a(buf, 16, 0, 2, scratch, &p) == -1, "a zero width was accepted");
	CHECK(cb_ndi_uyva_to_i42a(buf, 16, 4, 0, scratch, &p) == -1, "a zero height was accepted");
	CHECK(cb_ndi_uyva_to_i42a(buf, 7, 4, 2, scratch, &p) == -1, "a stride shorter than the row was accepted");

	if (errors)
		fprintf(stderr, "%d check(s) failed\n", errors);
	return errors ? 1 : 0;
}
"#;

#[test]
fn a_uyva_frame_splits_into_i42a_byte_for_byte() {
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("ndi_uyva_i42a_159_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let harness = dir.join("harness.c");
    let bin = dir.join("harness.bin");
    fs::write(&harness, HARNESS).expect("write the harness");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = std::process::Command::new(&cc)
        .args([
            "-std=gnu11",
            "-Wall",
            "-Wextra",
            "-Wformat=2",
            "-Werror",
            "-O1",
        ])
        .arg("-I")
        .arg(root().join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#159: could not run the C compiler `{cc}` ({e})"));
    assert!(
        out.status.success(),
        "obs#159: ndi-uyva.h does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = std::process::Command::new(&bin)
        .output()
        .expect("obs#159: the harness did not run");
    assert!(
        run.status.success(),
        "obs#159: the UYVA -> I42A split is wrong (exit {:?}):\n{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The receiver asks for the sender's native format and hands a UYVA frame to OBS as I42A through
/// the helper. Upstream mapped UYVA to UYVY, which dropped the alpha.
#[test]
fn the_receiver_takes_native_uyva_and_outputs_i42a() {
    let src = repo("vendor/distroav/src/ndi-source.cpp");
    assert!(
        src.contains("#include \"ndi-uyva.h\""),
        "obs#159: ndi-source.cpp must use ndi-uyva.h"
    );
    assert!(
        src.contains("recv_desc.color_format = NDIlib_recv_color_format_fastest;"),
        "obs#159: the receiver must ask for the sender's native format (fastest)"
    );
    assert!(
        !src.contains("NDIlib_recv_color_format_UYVY_BGRA"),
        "obs#159: no receiver may ask for UYVY_BGRA (the SDK's BGRA conversion of an alpha sender)"
    );
    let uyva = src
        .find("case NDIlib_FourCC_type_UYVA:")
        .expect("obs#159: the UYVA case is missing");
    let tail = &src[uyva..];
    let end = tail
        .find("break;")
        .expect("obs#159: the UYVA case has no break");
    let case = &tail[..end];
    assert!(
        case.contains("VIDEO_FORMAT_I42A") && case.contains("cb_ndi_uyva_to_i42a("),
        "obs#159: a UYVA frame must go to OBS as I42A via cb_ndi_uyva_to_i42a:\n{case}"
    );
    assert!(
        case.contains("for (int i = 0; i < 4; i++)"),
        "obs#159: all four I42A planes (alpha included) must reach the OBS frame:\n{case}"
    );

    // The reused frame struct: an unsupported FourCC is dropped (never sent with the previous
    // frame's format and planes), and every other format sets all four planes, with I420 / NV12
    // chroma after the luma (an HX sender decoded by the SDK, reachable with `fastest`).
    let def = &src[src
        .find("ERR-430 - NDI Source uses an unsupported video pixel format")
        .expect("obs#159: the unsupported-format case is missing")..];
    let def = &def[..def
        .find("auto config = &source->config;")
        .expect("obs#159: the code after the format switch")];
    assert!(
        def.contains("return;"),
        "obs#159: an unsupported FourCC must drop the frame:\n{def}"
    );
    let planes = &src[src
        .find("if (obs_video_frame->format != VIDEO_FORMAT_I42A) {")
        .expect("obs#159: the non-I42A plane setup is missing")..];
    let planes = &planes[..planes
        .find("obs#159: which format")
        .expect("obs#159: the log follows")];
    for needle in [
        "cb_ndi_yuv420_planes(",
        "obs_video_frame->format == VIDEO_FORMAT_NV12, &planes);",
        "obs_video_frame->format == VIDEO_FORMAT_I420 ||",
        "obs_video_frame->data[i] = (i == 0 || planar) ? planes.data[i] : nullptr;",
        "obs_video_frame->linesize[i] = (i == 0 || planar) ? planes.linesize[i] : 0;",
    ] {
        assert!(
            planes.contains(needle),
            "obs#159: the plane setup lacks `{needle}`:\n{planes}"
        );
    }

    // Every accepted frame re-arms the once-per-format drop log: the reset sits after every drop
    // path and before the format log block (which runs only on a change), so no `return;` lies
    // between it and the frame going to OBS.
    let log = src
        .find("obs#159: which format")
        .expect("obs#159: the format log");
    // one tab: the function's top level, never inside a condition (an I42A frame must re-arm too)
    let rearm = src
        .find("\n\tsource->logged_drop_fourcc = 0;")
        .expect("obs#159: an accepted frame must clear logged_drop_fourcc");
    let output = src[log..]
        .find("obs_source_output_video(obs_source, obs_video_frame);")
        .map(|i| log + i)
        .expect("obs#159: the output call after the format log");
    assert!(
        rearm < log,
        "obs#159: the drop-log re-arm must run for every accepted frame, not only inside the \
         format-change log block"
    );
    assert!(
        src[rearm..output].matches("return;").count() == 0,
        "obs#159: nothing between the re-arm and obs_source_output_video may drop the frame"
    );
}
