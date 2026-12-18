/*
 * obs#159: an NDI UYVA frame handed to OBS as I42A (planar 4:2:2 + alpha), no BGRA conversion.
 *
 * The receiver asks the NDI SDK for NDIlib_recv_color_format_fastest, so a sender with alpha
 * arrives in its native UYVA: a packed UYVY plane (line_stride_in_bytes per row), followed right
 * after it by an alpha plane of line_stride_in_bytes / 2 bytes per row. OBS has no packed 4:2:2 +
 * alpha format, but it
 * uploads and converts VIDEO_FORMAT_I42A (Y, U, V full height, U and V half width, then A). This
 * splits the UYVY plane into Y, U and V in one pass; the alpha plane is passed through by pointer.
 *
 * Before (UYVY_BGRA): the SDK converted every frame of an alpha sender to BGRA on the receive
 * thread (8.3 MB at 1080p), which OBS then copied twice more (cache_video, the texture upload).
 * strih-pp's hidden CG-obs (RESOLUME-PP SP-program) cost the JPEG XS decoders their CPU.
 *
 * Pure C (no libobs, no NDI types), so tests/vendored/tests/ndi_uyva_i42a_159.rs compiles it alone.
 */
#pragma once

#include <stddef.h>
#include <stdint.h>

/* The chroma width of a 4:2:2 row: OBS's HALF(width). */
static inline uint32_t cb_ndi_uyva_chroma_width(uint32_t width)
{
	return (width + 1) / 2;
}

/* Bytes of the scratch buffer that holds the Y, U and V planes (alpha is not copied). */
static inline size_t cb_ndi_uyva_scratch_size(uint32_t width, uint32_t height)
{
	return (size_t)width * height + 2 * (size_t)cb_ndi_uyva_chroma_width(width) * height;
}

/* The planes of one I42A frame: data and linesize per plane, in OBS's order (Y, U, V, A). */
struct cb_ndi_i42a_planes {
	uint8_t *data[4];
	uint32_t linesize[4];
};

/*
 * Split one UYVA frame into I42A.
 * - src: the frame's p_data. The UYVY plane has `stride` bytes per row (>= 4 * chroma width, 4 bytes
 *   per U Y V Y pair);
 *   the alpha plane starts at src + stride * height with stride / 2 bytes per row (the NDI SDK
 *   documentation: "the alpha channel stride is stride/2"; = xres when the rows are unpadded).
 * - scratch: cb_ndi_uyva_scratch_size(width, height) bytes; it receives Y, then U, then V.
 * Fills `out` (Y/U/V point into scratch, A into src). Returns 0 on success, -1 on a bad argument
 * (nothing written then).
 */
static inline int cb_ndi_uyva_to_i42a(const uint8_t *src, uint32_t stride, uint32_t width, uint32_t height,
				      uint8_t *scratch, struct cb_ndi_i42a_planes *out)
{
	const uint32_t cw = cb_ndi_uyva_chroma_width(width);
	if (!src || !scratch || !out || width == 0 || height == 0 || stride < 4 * cw)
		return -1;

	uint8_t *y = scratch;
	uint8_t *u = y + (size_t)width * height;
	uint8_t *v = u + (size_t)cw * height;

	for (uint32_t row = 0; row < height; row++) {
		const uint8_t *s = src + (size_t)row * stride;
		uint8_t *yr = y + (size_t)row * width;
		uint8_t *ur = u + (size_t)row * cw;
		uint8_t *vr = v + (size_t)row * cw;
		const uint32_t pairs = width / 2;
		for (uint32_t i = 0; i < pairs; i++) {
			ur[i] = s[4 * i + 0];
			yr[2 * i + 0] = s[4 * i + 1];
			vr[i] = s[4 * i + 2];
			yr[2 * i + 1] = s[4 * i + 3];
		}
		if (width & 1) { /* an odd width: the last pair carries one luma sample */
			ur[pairs] = s[4 * pairs + 0];
			yr[2 * pairs] = s[4 * pairs + 1];
			vr[pairs] = s[4 * pairs + 2];
		}
	}

	out->data[0] = y;
	out->data[1] = u;
	out->data[2] = v;
	out->data[3] = (uint8_t *)(src + (size_t)stride * height);
	out->linesize[0] = width;
	out->linesize[1] = cw;
	out->linesize[2] = cw;
	out->linesize[3] = stride / 2;
	return 0;
}

/*
 * The planes of a planar 4:2:0 frame the NDI SDK hands over in one buffer (an HX sender it decoded,
 * reachable with NDIlib_recv_color_format_fastest), laid out as the NDI header describes: the luma
 * rows (`stride` bytes each), then right after them
 * - I420 (nv12 = 0): U, then V, (height + 1) / 2 rows of stride / 2 bytes each;
 * - NV12 (nv12 = 1): interleaved UV, (height + 1) / 2 rows of `stride` bytes.
 * Every one of the four planes is set (unused ones NULL / 0): the caller's frame struct is reused.
 */
static inline void cb_ndi_yuv420_planes(uint8_t *p, uint32_t stride, uint32_t height, int nv12,
					struct cb_ndi_i42a_planes *out)
{
	for (int i = 0; i < 4; i++) {
		out->data[i] = NULL;
		out->linesize[i] = 0;
	}
	out->data[0] = p;
	out->linesize[0] = stride;
	out->data[1] = p + (size_t)stride * height;
	if (nv12) {
		out->linesize[1] = stride;
	} else {
		out->linesize[1] = stride / 2;
		out->data[2] = out->data[1] + (size_t)(stride / 2) * ((height + 1) / 2);
		out->linesize[2] = stride / 2;
	}
}
