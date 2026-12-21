//! obs#171 (part of #163): since the obs#155 pass, strih-snv's graphics thread needs 22-27 ms per
//! tick instead of 13-18 ms. About half of it is `memcpy` in `gs_texture_set_image`: libobs copies
//! every async frame twice, once on the source thread into its frame cache (`copy_frame_data`) and
//! once on the graphics thread into the texture's pixel buffer. On the box one 1080p I422 frame
//! costs 2.3-2.7 ms there, and the pass alone uploads four of them each tick.
//!
//! The fix (design: issue comment 7916278286): on Linux GL an async source's cached frame lives in
//! a slot of a persistently mapped pixel buffer (`libobs/obs-async-slots.h`). `cache_video` takes a
//! free slot before it allocates, so `copy_frame_data` writes the frame straight into GPU-visible
//! memory on the source thread. The graphics thread uploads it with `glTexSubImage2D` from the
//! slot (`gs_texture_set_image_from_buffer`) and fences it: no CPU copy there. A slot is reused
//! only when nothing references its frame AND the GPU has read it (the graphics thread polls the
//! fences and sets an atomic flag; the source thread never calls GL). Every other frame (an async
//! filter's output, a frame past the pool's cap, D3D11, Metal) keeps today's copy.
//!
//! The harness runs the shipped pool against stub gs_* functions that fail on a GL call outside
//! the graphics context and on a slot written while its upload is still on the GPU. The rest pins
//! the wiring in obs-source.c and the two backends.
//!
//! RED: there is no obs-async-slots.h, no upload-buffer API and no wiring.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#171: read {rel}: {e}"))
}

/// The source with `//` and `/* */` comments blanked, so a mention in a comment proves nothing.
fn code(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c as char);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
        } else if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    out
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The body of the function whose definition starts with `head` (up to its matching brace).
fn body<'a>(src: &'a str, head: &str) -> &'a str {
    assert_eq!(
        src.matches(head).count(),
        1,
        "obs#171: `{head}` must appear exactly once"
    );
    let start = src.find(head).unwrap();
    let open = start + src[start..].find('{').expect("obs#171: no body");
    let mut depth = 0usize;
    for (k, ch) in src[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open..=open + k];
                }
            }
            _ => {}
        }
    }
    panic!("obs#171: `{head}` never closes")
}

fn at(hay: &str, needle: &str, what: &str) -> usize {
    hay.find(needle)
        .unwrap_or_else(|| panic!("obs#171: {what}: no `{needle}`"))
}

const OBS_SOURCE: &str = "vendor/obs-studio/libobs/obs-source.c";
const GL_TEXTURE2D: &str = "vendor/obs-studio/libobs-opengl/gl-texture2d.c";
const D3D11: &str = "vendor/obs-studio/libobs-d3d11/d3d11-subsystem.cpp";

const HARNESS: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "util/threading.h"
#include "media-io/video-frame.h"

/* libobs's frame, the fields the pool uses (obs.h needs the generated obsconfig.h) */
struct obs_source_frame {
	uint8_t *data[MAX_AV_PLANES];
	uint32_t linesize[MAX_AV_PLANES];
	uint32_t width;
	uint32_t height;
	uint64_t timestamp;
	enum video_format format;
	volatile long refs;
	bool prev_frame;
};

static int errors;
#define FAIL(...) (fprintf(stderr, __VA_ARGS__), fprintf(stderr, "\n"), errors++)

/* bmem for video-frame.c and the pool */
void *bmalloc(size_t size) { return malloc(size ? size : 1); }
void *brealloc(void *ptr, size_t size) { return realloc(ptr, size); }
void bfree(void *ptr) { free(ptr); }
int base_get_alignment(void) { return 32; }

/* ---- the graphics backend: GL calls only inside the graphics context, never under async_mutex ---- */
static bool in_graphics;    /* the harness is the graphics thread inside the context */
static bool in_lock;        /* the harness holds the source's async_mutex */
static bool d3d11;          /* the D3D11 backend: no upload buffer, set_image_from_buffer fails */
static bool refuse_uploads; /* a GL backend whose every upload from a buffer fails (a GL error) */
static int created, destroyed, uploads, refused, unfit, fences_polled;

/* graphics.h's answer of gs_texture_set_image_from_buffer */
enum gs_buffer_upload {
	GS_BUFFER_UPLOAD_UNFIT = 0,
	GS_BUFFER_UPLOAD_DONE = 1,
	GS_BUFFER_UPLOAD_FAILED = 2,
};

typedef struct gs_texture { uint32_t width, height, pixel; } gs_texture_t;
typedef struct gs_upload_buffer {
	uint8_t *mem;
	size_t size;
	bool fence;     /* an upload from the buffer is on the GPU */
	bool signalled; /* the harness's GPU has finished it */
} gs_upload_buffer_t;

#define GL_ONLY(fn)                                                                                          \
	do {                                                                                                 \
		if (!in_graphics)                                                                            \
			FAIL("%s outside the graphics context (the source thread never calls GL)", fn);     \
		if (in_lock)                                                                                 \
			FAIL("%s under async_mutex (a wait for the graphics lock would stall cache_video)", fn); \
	} while (0)

static gs_upload_buffer_t *gs_upload_buffer_create(size_t size)
{
	GL_ONLY("gs_upload_buffer_create");
	if (d3d11)
		return NULL;
	gs_upload_buffer_t *b = calloc(1, sizeof(*b));
	b->mem = calloc(1, size);
	b->size = size;
	created++;
	return b;
}
static void gs_upload_buffer_destroy(gs_upload_buffer_t *b)
{
	GL_ONLY("gs_upload_buffer_destroy");
	if (!b)
		return;
	destroyed++;
	free(b->mem);
	free(b);
}
static uint8_t *gs_upload_buffer_get_ptr(gs_upload_buffer_t *b)
{
	GL_ONLY("gs_upload_buffer_get_ptr");
	return b->mem;
}
static bool gs_upload_buffer_gpu_done(gs_upload_buffer_t *b)
{
	GL_ONLY("gs_upload_buffer_gpu_done");
	fences_polled++;
	if (b->fence && !b->signalled)
		return false;
	b->fence = false;
	return true;
}
static enum gs_buffer_upload gs_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *b, size_t offset,
							     uint32_t linesize)
{
	GL_ONLY("gs_texture_set_image_from_buffer");
	if (d3d11)
		return GS_BUFFER_UPLOAD_FAILED;
	/* the backend's own check, before any GL call: a texture row longer than the slot's line (an
	 * odd-width UYVY frame: 2w + 2 bytes against 2w; odd-width P010 or NV12 chroma) does not fit */
	if (linesize < tex->width * tex->pixel) {
		unfit++;
		return GS_BUFFER_UPLOAD_UNFIT;
	}
	if (refuse_uploads) {
		refused++;
		return GS_BUFFER_UPLOAD_FAILED;
	}
	if (offset + (size_t)linesize * (tex->height - 1) + (size_t)tex->width * tex->pixel > b->size)
		FAIL("an upload reads past the slot: offset %zu linesize %u", offset, linesize);
	uploads++;
	b->fence = true;
	b->signalled = false;
	return GS_BUFFER_UPLOAD_DONE;
}

#define OBS_ASYNC_SLOTS_STUBS 1
#include "obs-async-slots.h"

/* libobs defines the registry of slot frames in obs-source.c */
struct async_slot_registry obs_async_slot_registry = {PTHREAD_MUTEX_INITIALIZER, NULL};

/* the source thread writes a frame into what cache_video handed it */
static void write_frame(struct async_slot *s, uint8_t value)
{
	if (s->buffer->fence && !s->buffer->signalled)
		FAIL("the source thread writes a slot whose upload is still on the GPU");
	for (size_t c = 0; c < MAX_AV_PLANES; c++)
		if (s->frame.data[c])
			memset(s->frame.data[c], value, (size_t)s->frame.linesize[c] * 4);
}

/* async_tick, under async_mutex: what the pool needs. No graphics call. */
static void graphics_plan(struct async_slot_pool *p, enum video_format f, uint32_t w, uint32_t h, uint64_t now,
			  struct async_slots_plan *plan)
{
	in_lock = true;
	async_slots_plan(p, f, w, h, now, plan);
	in_lock = false;
}

/* async_slots_finish, after async_mutex: the GL work in the graphics context, the insert under the lock
 * again (lock order graphics -> async_mutex, as in the render) */
static void graphics_finish(struct async_slot_pool *p, struct async_slots_plan *plan, uint64_t now)
{
	if (!plan->num_drop && !plan->make)
		return;
	in_graphics = true;
	for (size_t i = 0; i < plan->num_drop; i++)
		async_slot_destroy(plan->drop[i]);
	struct async_slot *s = plan->make ? async_slot_make(plan) : NULL;
	in_lock = true;
	const bool kept = async_slots_insert(p, plan, s, now);
	in_lock = false;
	if (s && !kept)
		async_slot_destroy(s);
	in_graphics = false;
}

static struct async_slots_plan last; /* the last tick's plan */

static uint32_t graphics_tick(struct async_slot_pool *p, enum video_format f, uint32_t w, uint32_t h, uint64_t now)
{
	graphics_plan(p, f, w, h, now, &last);
	graphics_finish(p, &last, now);
	return last.events;
}

static void graphics_poll(struct async_slot_pool *p)
{
	in_graphics = true;
	async_slots_poll(p);
	in_graphics = false;
}

/* upload_raw_frame for a slot frame: every plane from the slot's pixel buffer */
static bool graphics_upload(struct async_slot_pool *p, struct async_slot *s, gs_texture_t *tex)
{
	bool all = true;
	in_graphics = true;
	for (size_t c = 0; c < 3; c++)
		all = async_slot_upload_plane(p, s, &tex[c], &s->frame, c) && all;
	in_graphics = false;
	return all;
}

static void graphics_free(struct async_slot_pool *p)
{
	in_graphics = true;
	async_slots_free(p);
	in_graphics = false;
}

int main(void)
{
	const uint32_t W = 64, H = 36;
	const enum video_format I422 = VIDEO_FORMAT_I422, I420 = VIDEO_FORMAT_I420;
	gs_texture_t tex[3] = {{W, H, 1}, {W / 2, H, 1}, {W / 2, H, 1}};
	struct async_slot_pool pool;
	uint64_t now = 1000000000ULL; /* the clock, ns: the main flow keeps it still */
	uint32_t ev = 0;
	memset(&pool, 0, sizeof(pool));

	/* no frame yet: nothing to make, no slot to take, no GL */
	if (async_slots_take(&pool, I422, W, H))
		return 10;
	if (async_slots_due(&pool, VIDEO_FORMAT_NONE, 0, 0, now))
		return 11;

	/* the first frame's layout is known: the graphics thread makes the pool and its first slot */
	ev = graphics_tick(&pool, I422, W, H, now);
	if (!(ev & ASYNC_SLOTS_RELAYOUT) || !(ev & ASYNC_SLOTS_GREW) || pool.live != 1 || created != 1)
		return 12;
	/* the slot's frame has libobs's plane layout (video_frame_init), each plane inside the buffer */
	{
		struct async_slot *s = pool.slots[0];
		uint32_t ls[MAX_AV_PLANES] = {0};
		video_frame_get_linesizes(ls, I422, W);
		for (size_t c = 0; c < 3; c++) {
			if (s->frame.linesize[c] != ls[c] || s->frame.data[c] != s->buffer->mem + s->offset[c])
				return 13;
			if (s->offset[c] % ASYNC_SLOT_PLANE_ALIGN || s->offset[c] + (size_t)ls[c] * H > s->buffer->size)
				return 14;
		}
		if (s->frame.data[3] || s->frame.format != I422 || s->frame.width != W || s->frame.height != H)
			return 15;
		/* obs_source_release_frame(NULL, frame) can tell a slot's frame (never bfree'd) from a heap one */
		struct obs_source_frame heap;
		memset(&heap, 0, sizeof(heap));
		if (!async_slot_frame_known(&s->frame) || async_slot_frame_known(&heap))
			return 16;
	}

	/* cache_video takes the slot; with every slot out the next take asks for one more */
	struct async_slot *a = async_slots_take(&pool, I422, W, H);
	if (!a || !a->out)
		return 20;
	write_frame(a, 1);
	if (async_slots_take(&pool, I422, W, H) || !pool.want || pool.misses != 1)
		return 21;
	/* another layout never gets a slot of this one */
	if (async_slots_take(&pool, I420, W, H) || async_slots_take(&pool, I422, W, H + 2))
		return 22;
	ev = graphics_tick(&pool, I422, W, H, now);
	if (ev != ASYNC_SLOTS_GREW || pool.live != 2 || pool.want)
		return 23;
	struct async_slot *b = async_slots_take(&pool, I422, W, H);
	if (!b || b == a)
		return 24;
	write_frame(b, 2);

	/* the graphics thread uploads slot a from its pixel buffer and fences it */
	if (!graphics_upload(&pool, a, tex) || uploads != 3 || os_atomic_load_bool(&a->gpu_done))
		return 30;
	/* a was the deinterlacer's previous frame; the renderer drops it: the slot is unreferenced, but
	 * its upload is on the GPU */
	a->frame.prev_frame = true;
	async_slot_return(a, now);
	if (a->out || async_slot_reusable(a))
		return 31;
	if (async_slots_take(&pool, I422, W, H) == a)
		return 32;
	/* a poll before the GPU is done changes nothing */
	graphics_poll(&pool);
	if (async_slot_reusable(a) || async_slots_take(&pool, I422, W, H) == a)
		return 33;
	/* the GPU read it: the next poll frees it, and only then cache_video gets it back */
	a->buffer->signalled = true;
	graphics_poll(&pool);
	if (!async_slot_reusable(a))
		return 34;
	if (async_slots_take(&pool, I422, W, H) != a)
		return 35;
	/* the slot comes back clean: its last frame's previous-frame mark never reaches the next frame
	 * (deinterlace_get_closest_frames would pair the wrong frames) */
	if (a->frame.prev_frame)
		return 36;
	write_frame(a, 3);

	/* a frame still referenced keeps its slot (the previous frame of a deinterlaced source), even
	 * with its GPU work done */
	graphics_poll(&pool);
	if (!b->out || async_slots_take(&pool, I422, W, H) == b)
		return 40;

	/* a plane a filter re-pointed is not the slot's: that plane takes the copy, and the buffer path
	 * stays on */
	{
		uint8_t other[64];
		uint8_t *keep = b->frame.data[1];
		b->frame.data[1] = other;
		in_graphics = true;
		const bool p0 = async_slot_upload_plane(&pool, b, &tex[0], &b->frame, 0);
		const bool p1 = async_slot_upload_plane(&pool, b, &tex[1], &b->frame, 1);
		in_graphics = false;
		b->frame.data[1] = keep;
		if (!p0 || p1 || pool.upload_failed)
			return 41;
	}

	/* the cap: never more than ASYNC_SLOTS_MAX live slots; past it a frame takes the copy path */
	for (int i = 0; i < 4 * ASYNC_SLOTS_MAX; i++) {
		if (!async_slots_take(&pool, I422, W, H))
			graphics_tick(&pool, I422, W, H, now);
	}
	if (pool.live != ASYNC_SLOTS_MAX)
		return 50;
	if (async_slots_take(&pool, I422, W, H) || pool.want || async_slots_due(&pool, I422, W, H, now))
		return 51;

	/* a new size retires every slot; one still referenced lives (and is still found) until it
	 * comes back, then the graphics thread destroys it */
	for (size_t i = 0; i < pool.num; i++)
		if (pool.slots[i] != b)
			async_slot_return(pool.slots[i], now);
	const int before = destroyed;
	ev = graphics_tick(&pool, I422, W * 2, H * 2, now);
	if (!(ev & ASYNC_SLOTS_RELAYOUT) || destroyed != before + ASYNC_SLOTS_MAX - 1)
		return 60;
	if (async_slot_of(&pool, &b->frame) != b || !b->retired)
		return 61;
	if (async_slot_reusable(b) || async_slots_take(&pool, I422, W, H))
		return 62;
	async_slot_return(b, now);
	if (!async_slots_due(&pool, I422, W * 2, H * 2, now))
		return 63;
	const uintptr_t gone = (uintptr_t)b;
	ev = graphics_tick(&pool, I422, W * 2, H * 2, now);
	if (!(ev & ASYNC_SLOTS_FREED) || destroyed != before + ASYNC_SLOTS_MAX)
		return 64;
	for (size_t i = 0; i < pool.num; i++)
		if ((uintptr_t)pool.slots[i] == gone)
			return 66;
	struct async_slot *big = async_slots_take(&pool, I422, W * 2, H * 2);
	if (!big || big->frame.width != W * 2)
		return 65;

	/* the source's destroy frees every slot, referenced or not */
	graphics_free(&pool);
	if (created != destroyed || pool.num || pool.live)
		return 70;

	/* D3D11 (and Metal, GL < 4.4): no upload buffer. The pool turns itself off once and every frame
	 * keeps the copy path; nothing asks the graphics thread again. */
	d3d11 = true;
	struct async_slot_pool dpool;
	memset(&dpool, 0, sizeof(dpool));
	ev = graphics_tick(&dpool, I422, W, H, now);
	if (!(ev & ASYNC_SLOTS_DISABLED) || (ev & ASYNC_SLOTS_UPLOAD_FAILED) || !dpool.disabled || dpool.num)
		return 80;
	for (int i = 0; i < 10; i++)
		if (async_slots_take(&dpool, I422, W, H) || async_slots_due(&dpool, I422, W, H, now))
			return 81;
	if (async_slots_due(&dpool, I422, W * 2, H, now))
		return 82;
	d3d11 = false;

	/* The plan is made under async_mutex and the slot after it: a slot made for a layout the pool left
	 * in between (the plan's generation) is destroyed, never inserted. */
	{
		struct async_slot_pool gp;
		struct async_slots_plan p1, p2;
		memset(&gp, 0, sizeof(gp));
		const int c0 = created, d0 = destroyed;
		graphics_plan(&gp, I422, W, H, now, &p1);
		if (!p1.make || gp.num)
			return 100;
		graphics_plan(&gp, I420, W, H, now, &p2);
		if (!(p2.events & ASYNC_SLOTS_RELAYOUT) || !p2.make)
			return 101;
		graphics_finish(&gp, &p1, now);
		if (gp.num || created != c0 + 1 || destroyed != d0 + 1)
			return 102;
		graphics_finish(&gp, &p2, now);
		if (gp.live != 1 || gp.slots[0]->frame.format != I420 || !(p2.events & ASYNC_SLOTS_GREW))
			return 103;
		/* a stale plan whose slot could not be made does not turn the pool off */
		graphics_plan(&gp, I422, W, H, now, &p1);
		graphics_plan(&gp, I420, W, H, now, &p2);
		d3d11 = true;
		graphics_finish(&gp, &p1, now);
		d3d11 = false;
		if (gp.disabled)
			return 104;
		graphics_finish(&gp, &p2, now);
		if (gp.disabled || gp.live != 1 || gp.slots[0]->frame.format != I420)
			return 105;
		graphics_free(&gp);
	}

	/* The backend refuses an upload from a slot: the buffer path stops at the first refusal (one
	 * error, not one per frame and plane), and the next tick turns the pool off and retires it. */
	{
		struct async_slot_pool up;
		memset(&up, 0, sizeof(up));
		graphics_tick(&up, I422, W, H, now);
		struct async_slot *s = async_slots_take(&up, I422, W, H);
		if (!s)
			return 110;
		refuse_uploads = true;
		const int r0 = refused;
		if (graphics_upload(&up, s, tex) || refused != r0 + 1 || !up.upload_failed)
			return 111;
		if (graphics_upload(&up, s, tex) || refused != r0 + 1)
			return 112;
		refuse_uploads = false;
		if (!async_slots_due(&up, I422, W, H, now))
			return 113;
		ev = graphics_tick(&up, I422, W, H, now);
		if (!(ev & ASYNC_SLOTS_DISABLED) || !(ev & ASYNC_SLOTS_UPLOAD_FAILED) || !up.disabled || up.live ||
		    !s->retired)
			return 114;
		if (async_slots_take(&up, I422, W, H) || async_slots_due(&up, I422, W, H, now))
			return 115;
		/* the retired slot goes once its frame is back; then the pool is quiet */
		async_slot_return(s, now);
		ev = graphics_tick(&up, I422, W, H, now);
		if (!(ev & ASYNC_SLOTS_FREED) || up.num)
			return 116;
		if (graphics_tick(&up, I422, W, H, now))
			return 117;
	}

	/* A burst grows the pool; slots nobody took for ASYNC_SLOTS_IDLE_NS are freed again (the pool
	 * shrinks like clean_cache). A slot still out, or taken again lately, stays. */
	{
		struct async_slot_pool ip;
		struct async_slot *x[3];
		memset(&ip, 0, sizeof(ip));
		const uint64_t t = now;
		graphics_tick(&ip, I422, W, H, t);
		for (int i = 0; i < 3; i++) {
			x[i] = async_slots_take(&ip, I422, W, H);
			if (!x[i]) {
				graphics_tick(&ip, I422, W, H, t);
				x[i] = async_slots_take(&ip, I422, W, H);
			}
			if (!x[i])
				return 120;
		}
		if (ip.live != 3)
			return 121;
		async_slot_return(x[1], t);
		async_slot_return(x[2], t);
		/* x[1] is taken again half way: it is in use */
		if (async_slots_take(&ip, I422, W, H) != x[1])
			return 122;
		async_slot_return(x[1], t + ASYNC_SLOTS_IDLE_NS / 2);
		if (async_slots_due(&ip, I422, W, H, t + ASYNC_SLOTS_IDLE_NS - 1) ||
		    graphics_tick(&ip, I422, W, H, t + ASYNC_SLOTS_IDLE_NS - 1) || ip.live != 3)
			return 123;
		const uintptr_t idle = (uintptr_t)x[2];
		ev = graphics_tick(&ip, I422, W, H, t + ASYNC_SLOTS_IDLE_NS);
		if (!(ev & ASYNC_SLOTS_SHRANK) || ip.live != 2)
			return 124;
		for (size_t i = 0; i < ip.num; i++)
			if ((uintptr_t)ip.slots[i] == idle)
				return 127;
		ev = graphics_tick(&ip, I422, W, H, t + ASYNC_SLOTS_IDLE_NS / 2 + ASYNC_SLOTS_IDLE_NS);
		if (!(ev & ASYNC_SLOTS_SHRANK) || ip.live != 1 || ip.num != 1 || ip.slots[0] != x[0])
			return 125;
		/* the one on screen stays however long */
		if (graphics_tick(&ip, I422, W, H, t + 100 * ASYNC_SLOTS_IDLE_NS) || ip.live != 1)
			return 126;
		graphics_free(&ip);
	}

	/* About every ASYNC_SLOTS_REPORT_NS a line with what changed: frames that found no slot and planes
	 * copied. Nothing when only slot uploads changed, nothing for a disabled pool. */
	{
		struct async_slot_pool rp;
		memset(&rp, 0, sizeof(rp));
		const uint64_t t = now;
		graphics_tick(&rp, I422, W, H, t);
		if (last.report)
			return 130;
		if (!async_slots_take(&rp, I422, W, H) || async_slots_take(&rp, I422, W, H))
			return 131;
		rp.uploads_copy += 3;
		rp.uploads_slot += 6;
		graphics_tick(&rp, I422, W, H, t + ASYNC_SLOTS_REPORT_NS - 1);
		if (last.report)
			return 132;
		graphics_tick(&rp, I422, W, H, t + ASYNC_SLOTS_REPORT_NS);
		if (!last.report || last.report_misses != 1 || last.report_copy != 3 || last.report_slot != 6)
			return 133;
		graphics_tick(&rp, I422, W, H, t + 2 * ASYNC_SLOTS_REPORT_NS);
		if (last.report)
			return 134;
		rp.uploads_slot += 6;
		graphics_tick(&rp, I422, W, H, t + 3 * ASYNC_SLOTS_REPORT_NS);
		if (last.report)
			return 135;
		rp.uploads_copy += 3;
		graphics_tick(&rp, I422, W, H, t + 4 * ASYNC_SLOTS_REPORT_NS - 1);
		if (last.report)
			return 136;
		graphics_tick(&rp, I422, W, H, t + 4 * ASYNC_SLOTS_REPORT_NS);
		if (!last.report || last.report_copy != 3 || last.report_misses)
			return 137;
		rp.disabled = true;
		rp.misses++;
		graphics_tick(&rp, I422, W, H, t + 6 * ASYNC_SLOTS_REPORT_NS);
		if (last.report)
			return 138;
		graphics_free(&rp);
	}

	/* A texture the slot's layout does not fit (an odd-width UYVY frame, odd-width P010 or NV12 chroma) is copied and
	 * counted; it never turns the pool off. Only a backend failure (a GL error) does. */
	{
		struct async_slot_pool fp;
		memset(&fp, 0, sizeof(fp));
		graphics_tick(&fp, I422, W, H, now);
		struct async_slot *s = async_slots_take(&fp, I422, W, H);
		if (!s)
			return 150;
		gs_texture_t wide = {W + 2, H, 1};
		const int u0 = unfit, r0 = refused;
		in_graphics = true;
		const bool up1 = async_slot_upload_plane(&fp, s, &wide, &s->frame, 0);
		const bool up2 = async_slot_upload_plane(&fp, s, &wide, &s->frame, 0);
		in_graphics = false;
		if (up1 || up2 || unfit != u0 + 2 || refused != r0 || fp.upload_failed || fp.uploads_unfit != 2)
			return 151;
		/* the planes that fit still go up from the slot */
		if (!graphics_upload(&fp, s, tex))
			return 152;
		if (async_slots_due(&fp, I422, W, H, now) || graphics_tick(&fp, I422, W, H, now) || fp.disabled)
			return 153;
		/* upload_frame_planes copies the two: a source whose layout never fits says nothing every 10 s */
		fp.uploads_copy += 2;
		graphics_tick(&fp, I422, W, H, now + ASYNC_SLOTS_REPORT_NS);
		if (last.report)
			return 154;
		/* a copy for another reason is reported, the planes that did not fit apart */
		in_graphics = true;
		async_slot_upload_plane(&fp, s, &wide, &s->frame, 0);
		in_graphics = false;
		fp.uploads_copy += 2;
		graphics_tick(&fp, I422, W, H, now + 2 * ASYNC_SLOTS_REPORT_NS);
		if (!last.report || last.report_copy != 2 || last.report_unfit != 1 || fp.uploads_unfit != 3)
			return 155;
		graphics_free(&fp);
	}

	/* A tick that grows the pool frees no idle slot: a slot asked for means the pool is short. */
	{
		struct async_slot_pool sp;
		memset(&sp, 0, sizeof(sp));
		const uint64_t t = now;
		graphics_tick(&sp, I422, W, H, t);
		struct async_slot *on = async_slots_take(&sp, I422, W, H);
		if (!on || async_slots_take(&sp, I422, W, H))
			return 160;
		graphics_tick(&sp, I422, W, H, t);
		struct async_slot *busy = async_slots_take(&sp, I422, W, H);
		if (!busy || sp.live != 2)
			return 161;
		/* busy is uploaded and dropped: free since t, its upload still on the GPU */
		if (!graphics_upload(&sp, busy, tex))
			return 162;
		async_slot_return(busy, t);
		/* ten seconds on, a take finds no slot (on is out, busy's fence is pending): one more slot */
		if (async_slots_take(&sp, I422, W, H) || !sp.want)
			return 163;
		ev = graphics_tick(&sp, I422, W, H, t + ASYNC_SLOTS_IDLE_NS);
		if (!(ev & ASYNC_SLOTS_GREW) || (ev & ASYNC_SLOTS_SHRANK) || sp.live != 3 ||
		    async_slot_of(&sp, &busy->frame) != busy)
			return 164;
		graphics_free(&sp);
	}

	/* every slot made was destroyed, and each left the registry */
	if (created != destroyed || obs_async_slot_registry.first)
		return 140;

	if (errors)
		return 90;
	printf("ok created=%d uploads=%d refused=%d polls=%d\n", created, uploads, refused, fences_polled);
	return 0;
}
"#;

/// The pool: a slot before an allocation, reuse only after the fence, a slot comes back clean, the
/// cap, a new layout, D3D11, a slot made for a layout the pool left, a refused upload, the idle
/// shrink, the 10 s line and the registry of slot frames.
#[test]
fn a_slot_is_taken_first_and_reused_only_after_the_gpu_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("h.c");
    fs::write(&src, HARNESS).unwrap();
    let bin = dir.path().join("h");
    let libobs = root().join("vendor/obs-studio/libobs");
    let out = Command::new("cc")
        .args([
            "-std=gnu11",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-O1",
            "-pthread",
            "-I",
        ])
        .arg(&libobs)
        .arg(&src)
        .arg(libobs.join("media-io/video-frame.c"))
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#171: run cc");
    assert!(
        out.status.success(),
        "obs#171: the harness does not build against obs-async-slots.h:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#171: run the harness");
    assert!(
        run.status.success(),
        "obs#171: the slot pool broke a contract (exit {:?}):\n{}{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

/// cache_video: a cached slot frame (unused, GPU done), then a pool slot, then an unused heap
/// frame, and only then an allocation.
#[test]
fn cache_video_takes_a_slot_before_it_allocates() {
    let src = code(&read(OBS_SOURCE));
    let cv = body(
        &src,
        "static inline struct obs_source_frame *cache_video(struct obs_source *source, const struct obs_source_frame *frame,",
    );
    let c = squash(cv);
    let reuse_slot = at(
        &c,
        "if (!af->used && af->slot && async_slot_reusable(af->slot))",
        "cache_video's cached-slot reuse",
    );
    let take = at(
        &c,
        "async_slots_take(&source->async_slots, format, frame->width, frame->height)",
        "cache_video's pool take",
    );
    let reuse_heap = at(
        &c,
        "if (!af->used && !af->slot)",
        "cache_video's heap reuse",
    );
    let alloc = at(
        &c,
        "obs_source_frame_create(format, frame->width, frame->height)",
        "cache_video's allocation",
    );
    assert!(
        reuse_slot < take && take < reuse_heap && reuse_heap < alloc,
        "obs#171: cache_video must try a cached slot, then the pool, then a heap frame, then allocate"
    );
    assert!(
        c.contains("new_frame = &slot->frame;"),
        "obs#171: a taken slot's frame is the cached frame"
    );
    assert!(
        !c.contains("gs_"),
        "obs#171: cache_video runs on the source thread and never calls the graphics API"
    );
    let entry = squash(body(
        &code(&read("vendor/obs-studio/libobs/obs-internal.h")),
        "struct async_frame {",
    ));
    assert!(
        entry.contains("struct async_slot *slot;"),
        "obs#171: a cache entry records its slot"
    );
}

/// upload_raw_frame (and the CONVERT_NONE path) upload a slot frame from the slot's buffer; any
/// other frame, or a plane the buffer path refuses, keeps gs_texture_set_image. The preload frame
/// is never a slot's and is uploaded from other threads, outside async_mutex, while async_tick may
/// change the pool: its uploads never touch the pool.
#[test]
fn upload_raw_frame_uses_the_buffer_path_for_a_slot_frame() {
    let src = code(&read(OBS_SOURCE));
    let planes = squash(body(&src, "static void upload_frame_planes("));
    let slot = at(
        &planes,
        "struct async_slot *slot = pool ? async_slot_of(pool, frame) : NULL;",
        "upload_frame_planes",
    );
    let buffer = at(
        &planes,
        "if (slot && async_slot_upload_plane(pool, slot, tex[c], frame, c))",
        "upload_frame_planes",
    );
    let copy = at(
        &planes,
        "gs_texture_set_image(tex[c], frame->data[c], frame->linesize[c], false); if (pool) pool->uploads_copy++;",
        "upload_frame_planes",
    );
    assert!(slot < buffer && buffer < copy);
    assert!(
        !planes.contains("source->"),
        "obs#171: upload_frame_planes reaches the pool only through its pool argument"
    );

    let raw = squash(body(&src, "static void upload_raw_frame("));
    assert!(
        raw.contains("upload_frame_planes(pool, tex, frame);")
            && !raw.contains("gs_texture_set_image("),
        "obs#171: upload_raw_frame goes through upload_frame_planes"
    );
    let texrender = squash(body(&src, "static bool update_async_texrender("));
    assert!(texrender.contains("upload_raw_frame(pool, tex, frame);"));
    let from = squash(body(&src, "static bool update_async_textures_from("));
    assert!(
        from.contains("return update_async_texrender(source, frame, tex, texrender, pool);")
            && from.contains("upload_frame_planes(pool, one, frame);")
            && !from.contains("gs_texture_set_image("),
        "obs#171: the CONVERT_NONE upload (a BGRA frame) goes through upload_frame_planes too"
    );
    let textures = squash(body(
        &src,
        "bool update_async_textures(struct obs_source *source,",
    ));
    assert!(
        textures.contains(
            "return update_async_textures_from(source, frame, tex, texrender, &source->async_slots);"
        ),
        "obs#171: a frame of the async cache is uploaded with the source's pool"
    );
    for head in [
        "void obs_source_show_preloaded_video(obs_source_t *source)",
        "static void obs_source_set_video_frame_internal(obs_source_t *source, const struct obs_source_frame *frame)",
    ] {
        let b = squash(body(&src, head));
        assert!(
            b.contains("update_async_textures_from(source, source->async_preload_frame, source->async_textures, source->async_texrender, NULL);")
                && !b.contains("update_async_textures("),
            "obs#171: {head} uploads the preload frame without the pool"
        );
    }

    // the fences are polled on the graphics thread, inside the render, before this tick's upload
    let update = squash(body(
        &src,
        "static void obs_source_update_async_video(obs_source_t *source)",
    ));
    let poll = at(
        &update,
        "async_slots_poll(&source->async_slots);",
        "obs_source_update_async_video",
    );
    let get = at(
        &update,
        "obs_source_get_frame(source);",
        "obs_source_update_async_video",
    );
    assert!(
        poll < get,
        "obs#171: poll the fences before the tick's frame is uploaded"
    );
}

/// The pool's work is decided in async_tick under async_mutex, with no graphics call
/// (async_slots_plan). Its GL work runs after the lock in async_slots_finish, inside the graphics
/// context, and the new slot goes in under the lock again (graphics -> async_mutex, the render's
/// order). A wait for the graphics lock (gpu-encode start/stop holds it ~30 ms, obs#103) then never
/// holds async_mutex, so cache_video on the receive thread never waits behind it.
#[test]
fn the_graphics_thread_makes_the_pool_outside_async_mutex() {
    let src = code(&read(OBS_SOURCE));
    let tick = squash(body(&src, "static void async_tick(obs_source_t *source)"));
    let lock = at(
        &tick,
        "pthread_mutex_lock(&source->async_mutex);",
        "async_tick",
    );
    let plan = at(
        &tick,
        "async_slots_plan(&source->async_slots, source->async_cache_format, source->async_cache_width, source->async_cache_height, os_gettime_ns(), &slots_plan);",
        "async_tick",
    );
    let unlock = at(
        &tick,
        "pthread_mutex_unlock(&source->async_mutex);",
        "async_tick",
    );
    let finish = at(
        &tick,
        "async_slots_finish(source, &slots_plan);",
        "async_tick",
    );
    assert!(lock < plan && plan < unlock && unlock < finish);
    assert_eq!(tick.matches("pthread_mutex_lock(").count(), 1);
    for banned in [
        "gs_enter_context",
        "async_slot_make",
        "async_slots_insert",
        "async_slot_destroy",
        "async_slots_due",
        "blog(",
    ] {
        assert!(
            !tick.contains(banned),
            "obs#171: async_tick holds async_mutex; `{banned}` belongs in async_slots_finish"
        );
    }

    let fin = squash(body(
        &src,
        "static void async_slots_finish(obs_source_t *source, struct async_slots_plan *plan)",
    ));
    let what = "async_slots_finish";
    let enter = at(&fin, "gs_enter_context(obs->video.graphics);", what);
    let drop = at(&fin, "async_slot_destroy(plan->drop[i]);", what);
    let make = at(
        &fin,
        "struct async_slot *slot = plan->make ? async_slot_make(plan) : NULL;",
        what,
    );
    let relock = at(&fin, "pthread_mutex_lock(&source->async_mutex);", what);
    let reunlock = at(&fin, "pthread_mutex_unlock(&source->async_mutex);", what);
    let reject = at(&fin, "if (slot && !kept) async_slot_destroy(slot);", what);
    let leave = at(&fin, "gs_leave_context();", what);
    let log = at(&fin, "async_slots_log(source, plan);", what);
    assert!(
        enter < drop
            && drop < make
            && make < relock
            && relock < reunlock
            && reunlock < reject
            && reject < leave
            && leave < log,
        "obs#171: async_slots_finish: GL work in the context, the insert alone under the lock, the log last"
    );
    assert_eq!(
        &fin[relock..reunlock],
        "pthread_mutex_lock(&source->async_mutex); const bool kept = async_slots_insert(&source->async_slots, plan, slot, os_gettime_ns()); ",
        "obs#171: only the insert runs under the re-taken lock"
    );
    assert_eq!(fin.matches("pthread_mutex_lock(").count(), 1);
}

/// A slot frame's memory is its slot's: no path that drops a cached frame bfree's it.
#[test]
fn a_slot_frame_goes_back_to_its_pool_never_to_bfree() {
    let src = code(&read(OBS_SOURCE));
    let destroy = squash(body(
        &src,
        "static void async_frame_destroy(struct obs_source *source, struct obs_source_frame *frame)",
    ));
    assert!(destroy.contains(
        "struct async_slot *slot = async_slot_of(&source->async_slots, frame); if (slot) async_slot_return(slot, os_gettime_ns()); else obs_source_frame_destroy(frame);"
    ));
    for (head, what) in [
        ("static inline void obs_source_frame_decref(", "obs_source_frame_decref"),
        ("static void clean_cache(obs_source_t *source)", "clean_cache"),
        ("static inline void free_async_cache(struct obs_source *source)", "free_async_cache"),
        ("static void obs_source_output_video_internal(obs_source_t *source, const struct obs_source_frame *frame)", "obs_source_output_video_internal"),
    ] {
        let b = squash(body(&src, head));
        assert!(
            !b.contains("obs_source_frame_destroy("),
            "obs#171: {what} frees a cached frame with obs_source_frame_destroy (a slot frame would be bfree'd)"
        );
    }
    let release = squash(body(
        &src,
        "void obs_source_release_frame(obs_source_t *source, struct obs_source_frame *frame)",
    ));
    assert!(
        release.contains(
            "if (os_atomic_dec_long(&frame->refs) == 0) async_frame_destroy(source, frame);"
        ),
        "obs#171: the last release of a source's frame goes through async_frame_destroy"
    );
    // without its source a slot frame cannot go back to its pool, and its memory is the slot's
    // mapping: the registry of slot frames tells it from a heap frame, which is freed as before
    let known = at(
        &release,
        "if (!source) { if (async_slot_frame_known(frame)) blog(LOG_WARNING,",
        "obs_source_release_frame",
    );
    let heap = at(
        &release,
        "else obs_source_frame_destroy(frame); }",
        "obs_source_release_frame",
    );
    assert!(known < heap);
    assert_eq!(release.matches("obs_source_frame_destroy(").count(), 1);
    assert!(
        squash(&src).contains(
            "struct async_slot_registry obs_async_slot_registry = {PTHREAD_MUTEX_INITIALIZER, NULL};"
        ),
        "obs#171: obs-source.c defines the registry of slot frames"
    );
    // the definition, not its forward declaration (`...source);`)
    let defer = squash(body(
        &src,
        "static void obs_source_destroy_defer(struct obs_source *source)\n{",
    ));
    let decref = at(
        &defer,
        "obs_source_frame_decref(source, source->async_cache.array[i].frame);",
        "destroy_defer",
    );
    let enter = at(
        &defer,
        "gs_enter_context(obs->video.graphics);",
        "destroy_defer",
    );
    let free = at(
        &defer,
        "async_slots_free(&source->async_slots);",
        "destroy_defer",
    );
    let leave = at(&defer, "gs_leave_context();", "destroy_defer");
    assert!(decref < enter && enter < free && free < leave);

    // the previous frame of a deinterlaced source keeps its slot: only remove_async_frame marks a
    // cache entry unused, and deinterlace_process_last_frame calls it for the previous frame
    let deint = code(&read("vendor/obs-studio/libobs/obs-source-deinterlace.c"));
    let last = squash(body(
        &deint,
        "void deinterlace_process_last_frame(obs_source_t *s, uint64_t sys_time)",
    ));
    assert!(last.contains("if (s->prev_async_frame) { remove_async_frame(s, s->prev_async_frame); s->prev_async_frame = NULL; }"));

    // the previous frame's reference is taken before async_mutex is released: a free_async_cache in
    // between (a format change on the source thread) would give its slot back while it is uploaded
    let update = squash(body(
        &deint,
        "void deinterlace_update_async_video(obs_source_t *source)",
    ));
    let take = at(
        &update,
        "struct obs_source_frame *frame = source->prev_async_frame; source->prev_async_frame = NULL; if (frame) os_atomic_inc_long(&frame->refs); pthread_mutex_unlock(&source->async_mutex);",
        "deinterlace_update_async_video",
    );
    assert!(
        !update[take..]
            .split_once("pthread_mutex_unlock(&source->async_mutex);")
            .unwrap()
            .1
            .contains("os_atomic_inc_long"),
        "obs#171: no reference is taken on the previous frame after the unlock"
    );
}

/// GL: a persistently mapped, coherent buffer in client memory that the CPU may read; the upload
/// is glTexSubImage2D at the slot's offset plus a fence; the poll never waits.
#[test]
fn gl_uploads_from_a_persistent_buffer_and_fences_it() {
    let src = code(&read(GL_TEXTURE2D));
    let create = squash(body(
        &src,
        "gs_upload_buffer_t *device_upload_buffer_create(gs_device_t *device, size_t size)",
    ));
    for needle in [
        "if (!GLAD_GL_VERSION_4_4 && !GLAD_GL_ARB_buffer_storage) return NULL;",
        "GL_MAP_WRITE_BIT | GL_MAP_READ_BIT | GL_MAP_PERSISTENT_BIT | GL_MAP_COHERENT_BIT",
        "glBufferStorage(GL_PIXEL_UNPACK_BUFFER, buf->size, NULL, map | GL_CLIENT_STORAGE_BIT);",
        "buf->ptr = glMapBufferRange(GL_PIXEL_UNPACK_BUFFER, 0, buf->size, map);",
    ] {
        assert!(
            create.contains(needle),
            "obs#171: device_upload_buffer_create lacks `{needle}`"
        );
    }
    let set = squash(body(
        &src,
        "enum gs_buffer_upload device_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *buf, size_t offset,",
    ));
    // arguments that do not fit the texture are UNFIT, before any GL call; only a GL error FAILED
    let first_gl = at(
        &set,
        "gl_bind_buffer(GL_PIXEL_UNPACK_BUFFER, buf->buffer)",
        "set_image_from_buffer",
    );
    assert!(set[..first_gl].contains(
        "if (linesize % pixel || linesize < row || offset % pixel) return GS_BUFFER_UPLOAD_UNFIT;"
    ));
    assert!(
        !set[..first_gl].contains("GS_BUFFER_UPLOAD_FAILED")
            && !set[..first_gl].contains("return false"),
        "obs#171: a layout that does not fit is not a backend failure"
    );
    assert!(set.contains("return success ? GS_BUFFER_UPLOAD_DONE : GS_BUFFER_UPLOAD_FAILED;"));
    let bind = at(
        &set,
        "gl_bind_buffer(GL_PIXEL_UNPACK_BUFFER, buf->buffer)",
        "set_image_from_buffer",
    );
    let sub = at(
        &set,
        "glTexSubImage2D(tex->gl_target, 0, 0, 0, tex2d->width, tex2d->height, tex->gl_format, tex->gl_type, (const void *)(uintptr_t)offset);",
        "set_image_from_buffer",
    );
    let fence = at(
        &set,
        "buf->fence = glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);",
        "set_image_from_buffer",
    );
    assert!(bind < sub && sub < fence);
    assert!(
        !set.contains("memcpy") && !set.contains("glMapBuffer"),
        "obs#171: the buffer upload makes no CPU copy and maps nothing"
    );
    let done = squash(body(
        &src,
        "bool device_upload_buffer_gpu_done(gs_upload_buffer_t *buf)",
    ));
    assert!(
        done.contains("glClientWaitSync(buf->fence, 0, 0)"),
        "obs#171: the fence poll never waits and never flushes"
    );
    // the #505 path every other frame takes is unchanged
    let map = squash(body(
        &src,
        "bool gs_texture_map(gs_texture_t *tex, uint8_t **ptr, uint32_t *linesize)",
    ));
    assert!(map.contains("GL_MAP_WRITE_BIT | GL_MAP_INVALIDATE_BUFFER_BIT"));
}

/// D3D11 keeps its upload: no buffer, and the buffer upload says no.
#[test]
fn d3d11_has_no_upload_buffer_and_fails_the_upload() {
    let src = code(&read(D3D11));
    let create = squash(body(
        &src,
        "gs_upload_buffer_t *device_upload_buffer_create(gs_device_t *, size_t)",
    ));
    assert_eq!(create, "{ return nullptr; }");
    let set = squash(body(
        &src,
        "enum gs_buffer_upload device_texture_set_image_from_buffer(gs_texture_t *, gs_upload_buffer_t *, size_t, uint32_t)",
    ));
    assert_eq!(set, "{ return GS_BUFFER_UPLOAD_FAILED; }");
    let map = squash(body(
        &src,
        "bool gs_texture_map(gs_texture_t *tex, uint8_t **ptr, uint32_t *linesize)",
    ));
    assert!(
        map.contains("D3D11_MAP_WRITE_DISCARD"),
        "obs#171: D3D11's own upload is unchanged"
    );
}

/// libobs loads the five backend calls as optional (Metal and older backends have none) and a
/// missing one means no buffer / false, never a crash. The backend's names are device_*: dlsym on
/// the backend module also searches libobs, so an optional import named like libobs's own gs_*
/// wrapper would resolve to the wrapper on a backend that lacks it, and the wrapper would call itself.
#[test]
fn the_graphics_api_is_optional_per_backend() {
    let imports = code(&read(
        "vendor/obs-studio/libobs/graphics/graphics-imports.c",
    ));
    let exports = code(&read("vendor/obs-studio/libobs/graphics/device-exports.h"));
    for f in [
        "device_upload_buffer_create",
        "device_upload_buffer_destroy",
        "device_upload_buffer_get_ptr",
        "device_upload_buffer_gpu_done",
        "device_texture_set_image_from_buffer",
    ] {
        assert!(
            imports.contains(&format!("GRAPHICS_IMPORT_OPTIONAL({f});")),
            "obs#171: {f} must be an optional import"
        );
        assert!(
            exports.contains(&format!(" {f}(")) || exports.contains(&format!("*{f}(")),
            "obs#171: device-exports.h declares {f}"
        );
    }
    for wrapper in [
        "GRAPHICS_IMPORT_OPTIONAL(gs_upload_buffer",
        "GRAPHICS_IMPORT_OPTIONAL(gs_texture_set_image_from_buffer)",
    ] {
        assert!(
            !imports.contains(wrapper),
            "obs#171: `{wrapper}` is libobs's own wrapper name"
        );
    }
    let g = code(&read("vendor/obs-studio/libobs/graphics/graphics.c"));
    let create = squash(body(
        &g,
        "gs_upload_buffer_t *gs_upload_buffer_create(size_t size)",
    ));
    assert!(create.contains("if (!graphics->exports.device_upload_buffer_create) return NULL;"));
    for (head, call) in [
        (
            "void gs_upload_buffer_destroy(gs_upload_buffer_t *buf)",
            "graphics->exports.device_upload_buffer_destroy(buf);",
        ),
        (
            "uint8_t *gs_upload_buffer_get_ptr(gs_upload_buffer_t *buf)",
            "return graphics->exports.device_upload_buffer_get_ptr(buf);",
        ),
        (
            "bool gs_upload_buffer_gpu_done(gs_upload_buffer_t *buf)",
            "return graphics->exports.device_upload_buffer_gpu_done(buf);",
        ),
        (
            "enum gs_buffer_upload gs_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *buf, size_t offset,",
            "return graphics->exports.device_texture_set_image_from_buffer(tex, buf, offset, linesize);",
        ),
    ] {
        let b = squash(body(&g, head));
        assert!(b.contains(call), "obs#171: {head} calls `{call}`");
    }
    let set = squash(body(
        &g,
        "enum gs_buffer_upload gs_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *buf, size_t offset,",
    ));
    assert!(set.contains(
        "if (!graphics->exports.device_texture_set_image_from_buffer) return GS_BUFFER_UPLOAD_FAILED;"
    ));
    // no backend defines libobs's wrapper names
    for (file, what) in [(GL_TEXTURE2D, "GL"), (D3D11, "D3D11")] {
        let b = code(&read(file));
        for name in [
            "gs_upload_buffer_destroy(gs_upload_buffer_t",
            "gs_upload_buffer_get_ptr(gs_upload_buffer_t",
            "gs_upload_buffer_gpu_done(gs_upload_buffer_t",
            "gs_texture_set_image_from_buffer(gs_texture_t",
        ] {
            assert!(!b.contains(name), "obs#171: {what} defines `{name}`");
        }
    }
}

/// The pool header compiles in libobs, without the harness's stubs: obs-internal.h includes it,
/// built here against a minimal obsconfig.h (the build generates the real one).
#[test]
fn the_pool_header_compiles_in_libobs_without_the_stubs() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("obsconfig.h"),
        "#pragma once\n#define OBS_DATA_PATH \"share/obs\"\n#define OBS_PLUGIN_PATH \"lib\"\n\
         #define OBS_PLUGIN_DESTINATION \"lib\"\n#define OBS_RELEASE_CANDIDATE 0\n#define OBS_BETA 0\n",
    )
    .unwrap();
    let src = dir.path().join("t.c");
    fs::write(
        &src,
        "#include \"obs-internal.h\"\n#ifdef OBS_ASYNC_SLOTS_STUBS\n#error stubs\n#endif\n\
         int main(void) { struct async_slot_pool p = {0}; return (int)p.num + (int)ASYNC_SLOTS_MAX; }\n",
    )
    .unwrap();
    let vendor = root().join("vendor/obs-studio");
    let out = Command::new("cc")
        .args([
            "-std=gnu11",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fsyntax-only",
            "-I",
        ])
        .arg(dir.path())
        .arg("-I")
        .arg(vendor.join("libobs"))
        .arg("-I")
        .arg(vendor.join("deps/libcaption"))
        .arg(&src)
        .output()
        .expect("obs#171: run cc");
    assert!(
        out.status.success(),
        "obs#171: obs-async-slots.h does not compile in libobs:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// D3D11 and Metal have no upload buffer: that is one line per process, not one per async source,
/// and a source whose pool never uploaded logs nothing at its destroy. A refused upload is a warning
/// of its own source.
#[test]
fn a_backend_without_buffers_logs_once_per_process() {
    let src = code(&read(OBS_SOURCE));
    let log = squash(body(
        &src,
        "static void async_slots_log(obs_source_t *source, const struct async_slots_plan *plan)",
    ));
    let failed = at(
        &log,
        "if (plan->events & ASYNC_SLOTS_UPLOAD_FAILED) { blog(LOG_WARNING, \"async-slots '%s': the graphics backend refused an upload from a slot",
        "async_slots_log",
    );
    let none = at(
        &log,
        "} else if (plan->events & ASYNC_SLOTS_DISABLED) { if (!os_atomic_set_bool(&async_slots_none_logged, true)) blog(LOG_INFO, \"async-slots: no persistent upload buffer on this graphics backend",
        "async_slots_log",
    );
    let change = at(&log, "} else if (plan->events) {", "async_slots_log");
    let report = at(&log, "if (plan->report) blog(LOG_INFO,", "async_slots_log");
    assert!(failed < none && none < change && change < report);

    let defer = squash(body(
        &src,
        "static void obs_source_destroy_defer(struct obs_source *source)\n{",
    ));
    assert!(
        defer.contains("if (slots->num || slots->uploads_slot) blog(LOG_INFO,"),
        "obs#171: the destroy line only for a pool that had slots"
    );
}
