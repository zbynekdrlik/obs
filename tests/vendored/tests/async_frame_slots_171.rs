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
const SLOTS_H: &str = "vendor/obs-studio/libobs/obs-async-slots.h";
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

/* ---- the graphics backend: GL calls only inside the graphics context ---- */
static bool in_graphics;     /* the harness is the graphics thread inside the context */
static bool d3d11;           /* the D3D11 backend: no upload buffer, set_image_from_buffer false */
static int created, destroyed, uploads, fences_polled;

typedef struct gs_texture { uint32_t width, height, pixel; } gs_texture_t;
typedef struct gs_upload_buffer {
	uint8_t *mem;
	size_t size;
	bool fence;     /* an upload from the buffer is on the GPU */
	bool signalled; /* the harness's GPU has finished it */
} gs_upload_buffer_t;

#define GL_ONLY(fn) do { if (!in_graphics) FAIL("%s outside the graphics context (the source thread never calls GL)", fn); } while (0)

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
static bool gs_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *b, size_t offset, uint32_t linesize)
{
	GL_ONLY("gs_texture_set_image_from_buffer");
	if (d3d11)
		return false;
	if (offset + (size_t)linesize * (tex->height - 1) + (size_t)tex->width * tex->pixel > b->size)
		FAIL("an upload reads past the slot: offset %zu linesize %u", offset, linesize);
	uploads++;
	b->fence = true;
	b->signalled = false;
	return true;
}

#define OBS_ASYNC_SLOTS_STUBS 1
#include "obs-async-slots.h"

/* the source thread writes a frame into what cache_video handed it */
static void write_frame(struct async_slot *s, uint8_t value)
{
	if (s->buffer->fence && !s->buffer->signalled)
		FAIL("the source thread writes a slot whose upload is still on the GPU");
	for (size_t c = 0; c < MAX_AV_PLANES; c++)
		if (s->frame.data[c])
			memset(s->frame.data[c], value, (size_t)s->frame.linesize[c] * 4);
}

static void graphics_update(struct async_slot_pool *p, enum video_format f, uint32_t w, uint32_t h, uint32_t *events)
{
	*events = 0;
	if (!async_slots_due(p, f, w, h))
		return;
	in_graphics = true;
	*events = async_slots_update(p, f, w, h);
	in_graphics = false;
}

static void graphics_poll(struct async_slot_pool *p)
{
	in_graphics = true;
	async_slots_poll(p);
	in_graphics = false;
}

/* upload_raw_frame for a slot frame: every plane from the slot's pixel buffer */
static bool graphics_upload(struct async_slot *s, gs_texture_t *tex)
{
	bool all = true;
	in_graphics = true;
	for (size_t c = 0; c < 3; c++)
		all = async_slot_upload_plane(s, &tex[c], &s->frame, c) && all;
	in_graphics = false;
	return all;
}

int main(void)
{
	const uint32_t W = 64, H = 36;
	gs_texture_t tex[3] = {{W, H, 1}, {W / 2, H, 1}, {W / 2, H, 1}};
	struct async_slot_pool pool;
	uint32_t ev = 0;
	memset(&pool, 0, sizeof(pool));

	/* no frame yet: nothing to make, no slot to take, no GL */
	if (async_slots_take(&pool, VIDEO_FORMAT_I422, W, H))
		return 10;
	if (async_slots_due(&pool, VIDEO_FORMAT_NONE, 0, 0))
		return 11;

	/* the first frame's layout is known: the graphics thread makes the pool and its first slot */
	graphics_update(&pool, VIDEO_FORMAT_I422, W, H, &ev);
	if (!(ev & ASYNC_SLOTS_RELAYOUT) || !(ev & ASYNC_SLOTS_GREW) || pool.live != 1 || created != 1)
		return 12;
	/* the slot's frame has libobs's plane layout (video_frame_init), each plane inside the buffer */
	{
		struct async_slot *s = pool.slots[0];
		uint32_t ls[MAX_AV_PLANES] = {0};
		video_frame_get_linesizes(ls, VIDEO_FORMAT_I422, W);
		for (size_t c = 0; c < 3; c++) {
			if (s->frame.linesize[c] != ls[c] || s->frame.data[c] != s->buffer->mem + s->offset[c])
				return 13;
			if (s->offset[c] % ASYNC_SLOT_PLANE_ALIGN || s->offset[c] + (size_t)ls[c] * H > s->buffer->size)
				return 14;
		}
		if (s->frame.data[3] || s->frame.format != VIDEO_FORMAT_I422 || s->frame.width != W || s->frame.height != H)
			return 15;
	}

	/* cache_video takes the slot; with every slot out the next take asks for one more */
	struct async_slot *a = async_slots_take(&pool, VIDEO_FORMAT_I422, W, H);
	if (!a || !a->out)
		return 20;
	write_frame(a, 1);
	if (async_slots_take(&pool, VIDEO_FORMAT_I422, W, H) || !pool.want || pool.misses != 1)
		return 21;
	/* another layout never gets a slot of this one */
	if (async_slots_take(&pool, VIDEO_FORMAT_I420, W, H) || async_slots_take(&pool, VIDEO_FORMAT_I422, W, H + 2))
		return 22;
	graphics_update(&pool, VIDEO_FORMAT_I422, W, H, &ev);
	if (ev != ASYNC_SLOTS_GREW || pool.live != 2 || pool.want)
		return 23;
	struct async_slot *b = async_slots_take(&pool, VIDEO_FORMAT_I422, W, H);
	if (!b || b == a)
		return 24;
	write_frame(b, 2);

	/* the graphics thread uploads slot a from its pixel buffer and fences it */
	if (!graphics_upload(a, tex) || uploads != 3 || os_atomic_load_bool(&a->gpu_done))
		return 30;
	/* the renderer drops the frame: the slot is unreferenced, but its upload is on the GPU */
	async_slot_return(a);
	if (a->out || async_slot_reusable(a))
		return 31;
	if (async_slots_take(&pool, VIDEO_FORMAT_I422, W, H) == a)
		return 32;
	/* a poll before the GPU is done changes nothing */
	graphics_poll(&pool);
	if (async_slot_reusable(a) || async_slots_take(&pool, VIDEO_FORMAT_I422, W, H) == a)
		return 33;
	/* the GPU read it: the next poll frees it, and only then cache_video gets it back */
	a->buffer->signalled = true;
	graphics_poll(&pool);
	if (!async_slot_reusable(a))
		return 34;
	if (async_slots_take(&pool, VIDEO_FORMAT_I422, W, H) != a)
		return 35;
	write_frame(a, 3);

	/* a frame still referenced keeps its slot (the previous frame of a deinterlaced source), even
	 * with its GPU work done */
	graphics_poll(&pool);
	if (!b->out || async_slots_take(&pool, VIDEO_FORMAT_I422, W, H) == b)
		return 40;

	/* a plane a filter re-pointed is not the slot's: that plane takes the copy */
	{
		uint8_t other[64];
		uint8_t *keep = b->frame.data[1];
		b->frame.data[1] = other;
		in_graphics = true;
		const bool p0 = async_slot_upload_plane(b, &tex[0], &b->frame, 0);
		const bool p1 = async_slot_upload_plane(b, &tex[1], &b->frame, 1);
		in_graphics = false;
		b->frame.data[1] = keep;
		if (!p0 || p1)
			return 41;
	}

	/* the cap: never more than ASYNC_SLOTS_MAX live slots; past it a frame takes the copy path */
	for (int i = 0; i < 4 * ASYNC_SLOTS_MAX; i++) {
		if (!async_slots_take(&pool, VIDEO_FORMAT_I422, W, H))
			graphics_update(&pool, VIDEO_FORMAT_I422, W, H, &ev);
	}
	if (pool.live != ASYNC_SLOTS_MAX)
		return 50;
	if (async_slots_take(&pool, VIDEO_FORMAT_I422, W, H) || pool.want ||
	    async_slots_due(&pool, VIDEO_FORMAT_I422, W, H))
		return 51;

	/* a new size retires every slot; one still referenced lives (and is still found) until it
	 * comes back, then the graphics thread destroys it */
	for (size_t i = 0; i < pool.num; i++)
		if (pool.slots[i] != b)
			async_slot_return(pool.slots[i]);
	const int before = destroyed;
	graphics_update(&pool, VIDEO_FORMAT_I422, W * 2, H * 2, &ev);
	if (!(ev & ASYNC_SLOTS_RELAYOUT) || destroyed != before + ASYNC_SLOTS_MAX - 1)
		return 60;
	if (async_slot_of(&pool, &b->frame) != b || !b->retired)
		return 61;
	if (async_slot_reusable(b) || async_slots_take(&pool, VIDEO_FORMAT_I422, W, H))
		return 62;
	async_slot_return(b);
	if (!async_slots_due(&pool, VIDEO_FORMAT_I422, W * 2, H * 2))
		return 63;
	const uintptr_t gone = (uintptr_t)b;
	graphics_update(&pool, VIDEO_FORMAT_I422, W * 2, H * 2, &ev);
	if (!(ev & ASYNC_SLOTS_FREED) || destroyed != before + ASYNC_SLOTS_MAX)
		return 64;
	for (size_t i = 0; i < pool.num; i++)
		if ((uintptr_t)pool.slots[i] == gone)
			return 66;
	struct async_slot *big = async_slots_take(&pool, VIDEO_FORMAT_I422, W * 2, H * 2);
	if (!big || big->frame.width != W * 2)
		return 65;

	/* the source's destroy frees every slot, referenced or not */
	in_graphics = true;
	async_slots_free(&pool);
	in_graphics = false;
	if (created != destroyed || pool.num || pool.live)
		return 70;

	/* D3D11 (and Metal, GL < 4.4): no upload buffer. The pool turns itself off once and every frame
	 * keeps the copy path; nothing asks the graphics thread again. */
	d3d11 = true;
	struct async_slot_pool dpool;
	memset(&dpool, 0, sizeof(dpool));
	graphics_update(&dpool, VIDEO_FORMAT_I422, W, H, &ev);
	if (!(ev & ASYNC_SLOTS_DISABLED) || !dpool.disabled || dpool.num)
		return 80;
	for (int i = 0; i < 10; i++)
		if (async_slots_take(&dpool, VIDEO_FORMAT_I422, W, H) || async_slots_due(&dpool, VIDEO_FORMAT_I422, W, H))
			return 81;
	if (async_slots_due(&dpool, VIDEO_FORMAT_I422, W * 2, H))
		return 82;

	if (errors)
		return 90;
	printf("ok created=%d uploads=%d polls=%d\n", created, uploads, fences_polled);
	return 0;
}
"#;

/// The pool: a slot before an allocation, reuse only after the fence, the cap, a new layout, D3D11.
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
/// other frame, or a plane the buffer path refuses, keeps gs_texture_set_image.
#[test]
fn upload_raw_frame_uses_the_buffer_path_for_a_slot_frame() {
    let src = code(&read(OBS_SOURCE));
    let planes = squash(body(&src, "static void upload_frame_planes("));
    let slot = at(
        &planes,
        "struct async_slot *slot = async_slot_of(&source->async_slots, frame);",
        "upload_frame_planes",
    );
    let buffer = at(
        &planes,
        "if (slot && async_slot_upload_plane(slot, tex[c], frame, c))",
        "upload_frame_planes",
    );
    let copy = at(
        &planes,
        "gs_texture_set_image(tex[c], frame->data[c], frame->linesize[c], false);",
        "upload_frame_planes",
    );
    assert!(slot < buffer && buffer < copy);

    let raw = squash(body(&src, "static void upload_raw_frame("));
    assert!(
        raw.contains("upload_frame_planes(source, tex, frame);")
            && !raw.contains("gs_texture_set_image("),
        "obs#171: upload_raw_frame goes through upload_frame_planes"
    );
    let textures = squash(body(
        &src,
        "bool update_async_textures(struct obs_source *source,",
    ));
    assert!(
        textures.contains("upload_frame_planes(source, one, frame);")
            && !textures.contains("gs_texture_set_image("),
        "obs#171: the CONVERT_NONE upload (a BGRA frame) goes through upload_frame_planes too"
    );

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

/// The pool is made, grown and remade in async_tick on the graphics thread, under async_mutex,
/// inside the graphics context only when there is work.
#[test]
fn the_graphics_thread_makes_the_pool_in_async_tick() {
    let src = code(&read(OBS_SOURCE));
    let tick = squash(body(&src, "static void async_tick(obs_source_t *source)"));
    let lock = at(
        &tick,
        "pthread_mutex_lock(&source->async_mutex);",
        "async_tick",
    );
    let due = at(
        &tick,
        "if (async_slots_due(&source->async_slots, source->async_cache_format, source->async_cache_width, source->async_cache_height)) {",
        "async_tick",
    );
    let enter = at(
        &tick,
        "gs_enter_context(obs->video.graphics);",
        "async_tick",
    );
    let update = at(
        &tick,
        "async_slots_update(&source->async_slots,",
        "async_tick",
    );
    let leave = at(&tick, "gs_leave_context();", "async_tick");
    let unlock = at(
        &tick,
        "pthread_mutex_unlock(&source->async_mutex);",
        "async_tick",
    );
    assert!(lock < due && due < enter && enter < update && update < leave && leave < unlock);
    let log = at(&tick, "async_slots_log(source,", "async_tick");
    assert!(
        unlock < log,
        "obs#171: the pool's log line is written after async_mutex is released"
    );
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
        "struct async_slot *slot = async_slot_of(&source->async_slots, frame); if (slot) async_slot_return(slot); else obs_source_frame_destroy(frame);"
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
        "bool gs_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *buf, size_t offset, uint32_t linesize)",
    ));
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
        "bool gs_upload_buffer_gpu_done(gs_upload_buffer_t *buf)",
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
fn d3d11_has_no_upload_buffer_and_returns_false() {
    let src = code(&read(D3D11));
    let create = squash(body(
        &src,
        "gs_upload_buffer_t *device_upload_buffer_create(gs_device_t *, size_t)",
    ));
    assert_eq!(create, "{ return nullptr; }");
    let set = squash(body(
        &src,
        "bool gs_texture_set_image_from_buffer(gs_texture_t *, gs_upload_buffer_t *, size_t, uint32_t)",
    ));
    assert_eq!(set, "{ return false; }");
    let map = squash(body(
        &src,
        "bool gs_texture_map(gs_texture_t *tex, uint8_t **ptr, uint32_t *linesize)",
    ));
    assert!(
        map.contains("D3D11_MAP_WRITE_DISCARD"),
        "obs#171: D3D11's own upload is unchanged"
    );
}

/// libobs loads the five calls as optional (Metal and older backends have none) and a missing
/// one means no buffer / false, never a crash.
#[test]
fn the_graphics_api_is_optional_per_backend() {
    let imports = code(&read(
        "vendor/obs-studio/libobs/graphics/graphics-imports.c",
    ));
    for f in [
        "device_upload_buffer_create",
        "gs_upload_buffer_destroy",
        "gs_upload_buffer_get_ptr",
        "gs_upload_buffer_gpu_done",
        "gs_texture_set_image_from_buffer",
    ] {
        assert!(
            imports.contains(&format!("GRAPHICS_IMPORT_OPTIONAL({f});")),
            "obs#171: {f} must be an optional import"
        );
    }
    let g = code(&read("vendor/obs-studio/libobs/graphics/graphics.c"));
    let create = squash(body(
        &g,
        "gs_upload_buffer_t *gs_upload_buffer_create(size_t size)",
    ));
    assert!(create.contains("if (!graphics->exports.device_upload_buffer_create) return NULL;"));
    let set = squash(body(
        &g,
        "bool gs_texture_set_image_from_buffer(gs_texture_t *tex, gs_upload_buffer_t *buf, size_t offset, uint32_t linesize)",
    ));
    assert!(set.contains("if (!graphics->exports.gs_texture_set_image_from_buffer) return false;"));

    // the pool header compiles in libobs without the stubs
    let h = read(SLOTS_H);
    assert!(h.contains("#ifndef OBS_ASYNC_SLOTS_STUBS"));
}
