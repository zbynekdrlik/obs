/******************************************************************************
    Copyright (C) 2026 by the obs fork contributors

    This program is free software: you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation, either version 2 of the License, or
    (at your option) any later version.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with this program.  If not, see <http://www.gnu.org/licenses/>.
******************************************************************************/

#pragma once

/* obs#171 (part of #163): an async source's cached frames live in slots of persistently mapped pixel
 * buffers, so each frame is copied once, off the graphics thread.
 *
 * libobs copied every async frame twice: on the source thread into the source's frame cache
 * (cache_video -> copy_frame_data), and on the graphics thread into the texture's pixel buffer
 * (gs_texture_set_image). On strih-snv the second copy cost 2.3-2.7 ms of the graphics thread per
 * 1080p I422 frame. A slot is one frame whose planes sit in a buffer the GPU reads from
 * (gs_upload_buffer_create; GL: glBufferStorage, persistent and coherent, mapped once). cache_video
 * takes a slot, so copy_frame_data writes the frame straight into it, and the graphics thread only
 * runs glTexSubImage2D from the slot plus a fence (gs_texture_set_image_from_buffer).
 *
 * Who does what:
 * - the graphics thread decides the pool's work in async_tick, under async_mutex and with no graphics
 *   call (async_slots_plan: a new layout, a slot asked for, retired or idle slots to free). After the
 *   lock it frees and makes the slots inside the graphics context, then takes the lock again only to
 *   insert the new slot (async_slot_make, async_slots_insert). A wait for the graphics lock never
 *   holds async_mutex, so cache_video never waits behind it. It polls the fences before a source's
 *   upload (async_slots_poll) and uploads from the slot (async_slot_upload_plane);
 * - the source thread takes a slot in cache_video (async_slots_take, under async_mutex) and writes
 *   the frame into it after the lock. It never calls the graphics API;
 * - a slot's frame is never bfree'd: obs-source.c's async_frame_destroy gives the slot back
 *   (async_slot_return, under async_mutex), and obs_source_release_frame(NULL, frame) asks the
 *   registry of slot frames (async_slot_frame_known) before it frees a frame.
 *
 * A slot is written again only when nothing references its frame (its cache entry is unused, or it
 * is back in the pool) AND the GPU has read it (gpu_done: the graphics thread's poll sets it once the
 * upload's fence signalled). Every other frame keeps the copy: an async filter's output, a frame past
 * the cap or of another layout, D3D11, Metal and GL without buffer storage (there the pool turns
 * itself off at the first frame), and every frame after the backend refused an upload from a slot.
 *
 * tests/vendored/tests/async_frame_slots_171.rs runs this file against stub gs_* calls
 * (OBS_ASYNC_SLOTS_STUBS: the harness brings the types and the calls). */

#ifndef OBS_ASYNC_SLOTS_STUBS
#include "obs.h"
#include "util/threading.h"
#endif

#include <string.h>

/* video-frame.c's plane layout, the one obs_source_frame_create uses (no header declares them) */
void video_frame_get_linesizes(uint32_t linesize[MAX_AV_PLANES], enum video_format format, uint32_t width);
void video_frame_get_plane_heights(uint32_t heights[MAX_AV_PLANES], enum video_format format, uint32_t height);

/* The most slots a source keeps for its current layout. A slot is one frame (1080p I422: 4 MB of
 * pinned memory). A source with P frames queued needs about P + 3 slots: the queue, the frame on
 * screen, the frame released this tick (its upload stays on the GPU until the next render polls its
 * fence) and the frame cache_video is writing. With the default preload and no per-source latency
 * override, a genlock source's queue stops at its drop cap, preload 1 + reserve 4 = 5 frames
 * (genlock_source_drop_cap), so 8 = 5 + 3. A latency override raises the drop cap (100 ms: 6 + 4 =
 * 10 frames), and a deinterlaced source holds its previous frame too, one more. A frame past the cap
 * takes the copy, as before obs#171; the source's 10 s line counts those frames. */
#define ASYNC_SLOTS_MAX 8
/* live slots plus retired ones whose frames are still referenced after a size or format change */
#define ASYNC_SLOTS_CAPACITY 16
/* where each plane starts in a slot: a whole cache line, and a multiple of every texel size */
#define ASYNC_SLOT_PLANE_ALIGN 64
/* a live slot nothing took for this long is freed: a burst's slots do not stay pinned for the
 * source's lifetime (clean_cache does the same for heap frames) */
#define ASYNC_SLOTS_IDLE_NS (10ULL * 1000000000ULL)
/* the pool's counters line, about this often and only while frames find no slot or planes are copied */
#define ASYNC_SLOTS_REPORT_NS (10ULL * 1000000000ULL)

struct async_slot {
	struct obs_source_frame frame; /* data[] points into the mapping */
	gs_upload_buffer_t *buffer;
	uint8_t *ptr; /* the persistent mapping */
	size_t size;
	size_t offset[MAX_AV_PLANES];
	uint32_t linesize[MAX_AV_PLANES];
	volatile bool gpu_done; /* no upload from the slot is left on the GPU (graphics thread sets it) */
	bool out;               /* a cache entry or a frame reference holds the slot (async_mutex) */
	bool retired;           /* of an older layout: freed once it is back (async_mutex) */
	uint64_t free_since_ns; /* when it was made or last came back (async_mutex) */

	/* the registry of every source's slot frames (obs_async_slot_registry.mutex) */
	struct async_slot *reg_next;
	struct async_slot **reg_prev;
};

struct async_slot_pool {
	struct async_slot *slots[ASYNC_SLOTS_CAPACITY];
	size_t num;  /* slots[] in use, retired ones included */
	size_t live; /* slots of the current layout */

	/* the current layout */
	enum video_format format;
	uint32_t width;
	uint32_t height;
	size_t size;
	size_t offset[MAX_AV_PLANES];
	uint32_t linesize[MAX_AV_PLANES];
	uint64_t gen; /* a new layout or the pool turned off: a slot made for an older one is not inserted */

	bool want;          /* a take found no free slot: make one more (up to ASYNC_SLOTS_MAX) */
	bool disabled;      /* no upload buffer, or the backend refused an upload: every frame takes the copy */
	bool upload_failed; /* an upload from a slot failed in the backend (graphics thread) */

	/* for the log lines */
	uint64_t misses;        /* takes that found no slot (source thread, async_mutex) */
	uint64_t uploads_slot;  /* planes uploaded from a slot (graphics thread) */
	uint64_t uploads_copy;  /* planes uploaded with gs_texture_set_image (graphics thread) */
	uint64_t uploads_unfit; /* of those, planes whose texture row is longer than the slot's line */
	uint64_t report_ns;     /* the 10 s line's window start, and the counters there (async_mutex) */
	uint64_t reported_misses;
	uint64_t reported_slot;
	uint64_t reported_copy;
	uint64_t reported_unfit;
};

/* what the pool's tick did, for the caller's log line */
enum async_slots_event {
	ASYNC_SLOTS_GREW = 1,
	ASYNC_SLOTS_RELAYOUT = 2,
	ASYNC_SLOTS_DISABLED = 4,
	ASYNC_SLOTS_FREED = 8,          /* retired slots that were back */
	ASYNC_SLOTS_SHRANK = 16,        /* live slots nobody took for ASYNC_SLOTS_IDLE_NS */
	ASYNC_SLOTS_UPLOAD_FAILED = 32, /* with DISABLED: the backend refused an upload from a slot */
};

/* async_tick's decision, made under async_mutex and carried out after it (async_slots_finish) */
struct async_slots_plan {
	uint32_t events;

	/* out of the pool already: nothing references them; destroyed in the graphics context */
	struct async_slot *drop[ASYNC_SLOTS_CAPACITY];
	size_t num_drop;

	/* make one slot of this layout, inserted only while the pool is still at generation gen */
	bool make;
	uint64_t gen;
	enum video_format format;
	uint32_t width;
	uint32_t height;
	size_t size;
	size_t offset[MAX_AV_PLANES];
	uint32_t linesize[MAX_AV_PLANES];

	/* the pool for the log line, as the plan (and the insert) left it */
	size_t live;
	size_t num;
	uint64_t misses;
	uint64_t uploads_slot;
	uint64_t uploads_copy;
	uint64_t took_ns;

	/* the 10 s line: what changed over report_window_ns */
	bool report;
	uint64_t report_window_ns;
	uint64_t report_misses;
	uint64_t report_slot;
	uint64_t report_copy;
	uint64_t report_unfit;
};

/* Every source's slot frames, so obs_source_release_frame(NULL, frame), which has no source to ask,
 * never bfree's a slot's frame. Changed only when a slot is made or destroyed (graphics thread, never
 * under async_mutex). obs-source.c defines it. */
struct async_slot_registry {
	pthread_mutex_t mutex;
	struct async_slot *first;
};
extern struct async_slot_registry obs_async_slot_registry;

/* libobs's plane layout for one frame, each plane at an ASYNC_SLOT_PLANE_ALIGN boundary. False for a
 * frame with no planes. */
static inline bool async_slot_layout(enum video_format format, uint32_t width, uint32_t height,
				     size_t offset[MAX_AV_PLANES], uint32_t linesize[MAX_AV_PLANES], size_t *size)
{
	uint32_t heights[MAX_AV_PLANES];

	memset(heights, 0, sizeof(heights));
	memset(linesize, 0, sizeof(uint32_t) * MAX_AV_PLANES);
	memset(offset, 0, sizeof(size_t) * MAX_AV_PLANES);
	*size = 0;
	if (format == VIDEO_FORMAT_NONE || !width || !height)
		return false;

	video_frame_get_linesizes(linesize, format, width);
	video_frame_get_plane_heights(heights, format, height);
	for (size_t c = 0; c < MAX_AV_PLANES; c++) {
		if (!linesize[c] || !heights[c]) {
			linesize[c] = 0;
			continue;
		}
		const size_t plane = (size_t)linesize[c] * (size_t)heights[c];
		offset[c] = *size;
		*size += (plane + ASYNC_SLOT_PLANE_ALIGN - 1) & ~(size_t)(ASYNC_SLOT_PLANE_ALIGN - 1);
	}
	return *size != 0;
}

/* The slot whose frame this is (retired ones too), or NULL for a frame of the heap or of a filter.
 * Under async_mutex, or on the graphics thread: only the graphics thread changes slots[], under
 * async_mutex. Any other thread does not ask: obs_source_show_preloaded_video and
 * obs_source_set_video_frame upload the preload frame, never a slot's, with no pool
 * (upload_frame_planes). */
static inline struct async_slot *async_slot_of(const struct async_slot_pool *pool,
					       const struct obs_source_frame *frame)
{
	for (size_t i = 0; i < pool->num; i++) {
		if (&pool->slots[i]->frame == frame)
			return pool->slots[i];
	}
	return NULL;
}

/* Any thread: whether this frame is any source's slot frame. */
static inline bool async_slot_frame_known(const struct obs_source_frame *frame)
{
	bool known = false;

	pthread_mutex_lock(&obs_async_slot_registry.mutex);
	for (const struct async_slot *slot = obs_async_slot_registry.first; slot; slot = slot->reg_next) {
		if (&slot->frame == frame) {
			known = true;
			break;
		}
	}
	pthread_mutex_unlock(&obs_async_slot_registry.mutex);
	return known;
}

/* A cached slot frame cache_video may write again: of the current layout and off the GPU. */
static inline bool async_slot_reusable(const struct async_slot *slot)
{
	return !slot->retired && os_atomic_load_bool(&slot->gpu_done);
}

/* Whether the slot holds a frame of this layout (a format can change without a cache free, e.g.
 * BGRA to BGRX, before the graphics thread retires the slot). */
static inline bool async_slot_fits(const struct async_slot *slot, enum video_format format, uint32_t width,
				   uint32_t height)
{
	return slot->frame.format == format && slot->frame.width == width && slot->frame.height == height;
}

/* Source thread, under async_mutex: a free slot of this layout for a new cache entry, or NULL (the
 * frame takes the heap). A miss asks the graphics thread for one more slot. */
static inline struct async_slot *async_slots_take(struct async_slot_pool *pool, enum video_format format,
						  uint32_t width, uint32_t height)
{
	if (pool->disabled || !pool->size)
		return NULL;

	if (format != pool->format || width != pool->width || height != pool->height) {
		/* the graphics thread remakes the pool at its next tick */
		pool->misses++;
		return NULL;
	}

	for (size_t i = 0; i < pool->num; i++) {
		struct async_slot *slot = pool->slots[i];
		if (!slot->out && async_slot_reusable(slot)) {
			slot->out = true;
			return slot;
		}
	}

	pool->misses++;
	if (pool->live < ASYNC_SLOTS_MAX)
		pool->want = true;
	return NULL;
}

/* Under async_mutex: the slot's frame is gone (refs 0, or its cache entry was dropped). The slot comes
 * back clean: a frame cache_video puts in it later is a new frame, and a previous-frame mark of the
 * last one (deinterlacing) would pair it with the wrong frame. now_ns starts its idle time. */
static inline void async_slot_return(struct async_slot *slot, uint64_t now_ns)
{
	slot->out = false;
	slot->frame.prev_frame = false;
	slot->free_since_ns = now_ns;
}

/* A live slot nothing took for ASYNC_SLOTS_IDLE_NS (under async_mutex) */
static inline bool async_slot_idle(const struct async_slot *slot, uint64_t now_ns)
{
	return !slot->retired && !slot->out && now_ns > slot->free_since_ns &&
	       now_ns - slot->free_since_ns >= ASYNC_SLOTS_IDLE_NS;
}

/* Graphics thread, under async_mutex: whether the pool has work (a new layout, a slot asked for, a
 * retired or idle slot to free, a refused upload to act on). Cheap; async_slots_plan asks it every
 * tick. */
static inline bool async_slots_due(const struct async_slot_pool *pool, enum video_format format, uint32_t width,
				   uint32_t height, uint64_t now_ns)
{
	for (size_t i = 0; i < pool->num; i++) {
		if (pool->slots[i]->retired && !pool->slots[i]->out)
			return true;
	}
	if (pool->disabled)
		return false;
	if (pool->upload_failed)
		return true;
	if (format != VIDEO_FORMAT_NONE && width && height &&
	    (format != pool->format || width != pool->width || height != pool->height))
		return true;
	if (pool->want)
		return pool->live < ASYNC_SLOTS_MAX && pool->num < ASYNC_SLOTS_CAPACITY;
	for (size_t i = 0; i < pool->num; i++) {
		if (async_slot_idle(pool->slots[i], now_ns))
			return true;
	}
	return false;
}

/* The current layout's slots stop being handed out; each is freed once it is back. */
static inline void async_slots_retire(struct async_slot_pool *pool)
{
	for (size_t i = 0; i < pool->num; i++)
		pool->slots[i]->retired = true;
	pool->live = 0;
}

/* every slot from now on takes the copy */
static inline void async_slots_disable(struct async_slot_pool *pool)
{
	pool->disabled = true;
	pool->want = false;
	pool->gen++;
	async_slots_retire(pool);
}

static inline void async_slots_snapshot(const struct async_slot_pool *pool, struct async_slots_plan *plan)
{
	plan->format = pool->format;
	plan->width = pool->width;
	plan->height = pool->height;
	plan->size = pool->size;
	plan->live = pool->live;
	plan->num = pool->num;
	plan->misses = pool->misses;
	plan->uploads_slot = pool->uploads_slot;
	plan->uploads_copy = pool->uploads_copy;
}

/* Under async_mutex, every tick: the 10 s line when frames found no slot or planes were copied since
 * the last one. A disabled pool copies every frame by design and says so once; a plane that does not
 * fit a slot's line (an odd-width UYVY frame) is copied every frame by design and only counted. */
static inline void async_slots_report(struct async_slot_pool *pool, uint64_t now_ns, struct async_slots_plan *plan)
{
	if (!pool->report_ns || now_ns < pool->report_ns) {
		pool->report_ns = now_ns;
		pool->reported_misses = pool->misses;
		pool->reported_slot = pool->uploads_slot;
		pool->reported_copy = pool->uploads_copy;
		pool->reported_unfit = pool->uploads_unfit;
		return;
	}
	if (now_ns - pool->report_ns < ASYNC_SLOTS_REPORT_NS)
		return;

	const uint64_t copy = pool->uploads_copy - pool->reported_copy;
	const uint64_t unfit = pool->uploads_unfit - pool->reported_unfit;
	const bool changed = pool->misses != pool->reported_misses || copy > unfit;
	if (changed && !pool->disabled) {
		plan->report = true;
		plan->report_window_ns = now_ns - pool->report_ns;
		plan->report_misses = pool->misses - pool->reported_misses;
		plan->report_slot = pool->uploads_slot - pool->reported_slot;
		plan->report_copy = copy;
		plan->report_unfit = unfit;
	}
	pool->report_ns = now_ns;
	pool->reported_misses = pool->misses;
	pool->reported_slot = pool->uploads_slot;
	pool->reported_copy = pool->uploads_copy;
	pool->reported_unfit = pool->uploads_unfit;
}

/* Graphics thread, async_tick, under async_mutex, no graphics call: what the pool needs this tick.
 * Turns the pool off after a refused upload, remakes it for a new layout, takes the retired slots
 * that are back and the live ones idle for ASYNC_SLOTS_IDLE_NS out of it (plan->drop), and asks for
 * one more slot when a take found none (plan->make). The caller destroys and makes them after the
 * lock and inserts the new slot with async_slots_insert. */
static inline void async_slots_plan(struct async_slot_pool *pool, enum video_format format, uint32_t width,
				    uint32_t height, uint64_t now_ns, struct async_slots_plan *plan)
{
	memset(plan, 0, sizeof(*plan));

	if (async_slots_due(pool, format, width, height, now_ns)) {
		if (!pool->disabled && pool->upload_failed) {
			async_slots_disable(pool);
			plan->events |= ASYNC_SLOTS_DISABLED | ASYNC_SLOTS_UPLOAD_FAILED;
		}

		if (!pool->disabled && format != VIDEO_FORMAT_NONE && width && height &&
		    (format != pool->format || width != pool->width || height != pool->height)) {
			async_slots_retire(pool);
			pool->gen++;
			pool->format = format;
			pool->width = width;
			pool->height = height;
			/* the first frame of a layout asks for its first slot */
			pool->want =
				async_slot_layout(format, width, height, pool->offset, pool->linesize, &pool->size);
			plan->events |= ASYNC_SLOTS_RELAYOUT;
		}

		/* a slot asked for this tick is in use: the pool does not shrink while it grows */
		const bool grow = !pool->disabled && pool->want && pool->live < ASYNC_SLOTS_MAX &&
				  pool->num < ASYNC_SLOTS_CAPACITY;
		for (size_t i = pool->num; i > 0; i--) {
			struct async_slot *slot = pool->slots[i - 1];
			const bool back = slot->retired && !slot->out;
			const bool idle = !grow && async_slot_idle(slot, now_ns);
			if (!back && !idle)
				continue;
			plan->drop[plan->num_drop++] = slot;
			memmove(&pool->slots[i - 1], &pool->slots[i], (pool->num - i) * sizeof(pool->slots[0]));
			pool->num--;
			if (idle)
				pool->live--;
			plan->events |= back ? ASYNC_SLOTS_FREED : ASYNC_SLOTS_SHRANK;
		}

		if (grow) {
			plan->make = true;
			plan->gen = pool->gen;
			memcpy(plan->offset, pool->offset, sizeof(plan->offset));
			memcpy(plan->linesize, pool->linesize, sizeof(plan->linesize));
		}
		pool->want = false;
	}

	async_slots_report(pool, now_ns, plan);
	async_slots_snapshot(pool, plan);
}

/* Graphics thread, in the graphics context, NOT under async_mutex: a slot of the plan's layout, or
 * NULL when the backend has no upload buffer (or no memory for one). */
static inline struct async_slot *async_slot_make(const struct async_slots_plan *plan)
{
	gs_upload_buffer_t *buffer = gs_upload_buffer_create(plan->size);
	if (!buffer)
		return NULL;

	uint8_t *ptr = gs_upload_buffer_get_ptr(buffer);
	if (!ptr) {
		gs_upload_buffer_destroy(buffer);
		return NULL;
	}

	struct async_slot *slot = bzalloc(sizeof(struct async_slot));
	slot->buffer = buffer;
	slot->ptr = ptr;
	slot->size = plan->size;
	slot->frame.format = plan->format;
	slot->frame.width = plan->width;
	slot->frame.height = plan->height;
	for (size_t c = 0; c < MAX_AV_PLANES; c++) {
		if (!plan->linesize[c])
			continue;
		slot->offset[c] = plan->offset[c];
		slot->linesize[c] = plan->linesize[c];
		slot->frame.data[c] = ptr + plan->offset[c];
		slot->frame.linesize[c] = plan->linesize[c];
	}
	os_atomic_set_bool(&slot->gpu_done, true);

	pthread_mutex_lock(&obs_async_slot_registry.mutex);
	slot->reg_next = obs_async_slot_registry.first;
	slot->reg_prev = &obs_async_slot_registry.first;
	if (slot->reg_next)
		slot->reg_next->reg_prev = &slot->reg_next;
	obs_async_slot_registry.first = slot;
	pthread_mutex_unlock(&obs_async_slot_registry.mutex);
	return slot;
}

/* Graphics thread, in the graphics context, NOT under async_mutex: a slot no frame references */
static inline void async_slot_destroy(struct async_slot *slot)
{
	pthread_mutex_lock(&obs_async_slot_registry.mutex);
	*slot->reg_prev = slot->reg_next;
	if (slot->reg_next)
		slot->reg_next->reg_prev = slot->reg_prev;
	pthread_mutex_unlock(&obs_async_slot_registry.mutex);

	gs_upload_buffer_destroy(slot->buffer);
	bfree(slot);
}

/* Graphics thread, under async_mutex again (no graphics call): the plan's new slot goes into the pool.
 * False when the caller must destroy it: the pool left the plan's layout (or turned off) in between,
 * or it is full. A slot that could not be made turns a pool still at the plan's layout off: the
 * backend has no upload buffer (or no memory for one), so every frame takes the copy. */
static inline bool async_slots_insert(struct async_slot_pool *pool, struct async_slots_plan *plan,
				      struct async_slot *slot, uint64_t now_ns)
{
	bool kept = false;

	if (plan->make && !pool->disabled && plan->gen == pool->gen) {
		if (!slot) {
			async_slots_disable(pool);
			plan->events |= ASYNC_SLOTS_DISABLED;
		} else if (pool->live < ASYNC_SLOTS_MAX && pool->num < ASYNC_SLOTS_CAPACITY) {
			slot->free_since_ns = now_ns;
			pool->slots[pool->num++] = slot;
			pool->live++;
			plan->events |= ASYNC_SLOTS_GREW;
			kept = true;
		}
	}
	async_slots_snapshot(pool, plan);
	return kept;
}

/* Graphics thread, in the graphics context, before the source's upload: a slot whose uploads the GPU
 * finished may be written again. Never waits. */
static inline void async_slots_poll(struct async_slot_pool *pool)
{
	for (size_t i = 0; i < pool->num; i++) {
		struct async_slot *slot = pool->slots[i];
		if (!os_atomic_load_bool(&slot->gpu_done) && gs_upload_buffer_gpu_done(slot->buffer))
			os_atomic_set_bool(&slot->gpu_done, true);
	}
}

/* Graphics thread, in the graphics context: upload plane c of the slot's frame from the slot. False
 * when the plane is not the slot's (a filter re-pointed it), when the texture does not fit the slot's
 * layout (an odd-width UYVY frame: the texture row is 2w + 2 bytes, the line 2w; odd-width P010 or NV12 chroma) or when
 * the backend failed: the caller then copies it with gs_texture_set_image. A plane that does not fit
 * is only counted; the pool stays on for the frames that do. Only a backend failure (a GL error) stops
 * the buffer path for the pool (one backend error, not one per frame and plane); the next tick turns
 * the pool off. */
static inline bool async_slot_upload_plane(struct async_slot_pool *pool, struct async_slot *slot, gs_texture_t *tex,
					   const struct obs_source_frame *frame, size_t c)
{
	if (pool->upload_failed || !tex || !slot->linesize[c] || frame->data[c] != slot->ptr + slot->offset[c] ||
	    frame->linesize[c] != slot->linesize[c])
		return false;
	const enum gs_buffer_upload up =
		gs_texture_set_image_from_buffer(tex, slot->buffer, slot->offset[c], slot->linesize[c]);
	if (up == GS_BUFFER_UPLOAD_UNFIT) {
		pool->uploads_unfit++;
		return false;
	}
	if (up != GS_BUFFER_UPLOAD_DONE) {
		pool->upload_failed = true;
		return false;
	}
	os_atomic_set_bool(&slot->gpu_done, false);
	return true;
}

/* The source's destroy, in the graphics context: every slot, referenced or not. */
static inline void async_slots_free(struct async_slot_pool *pool)
{
	for (size_t i = 0; i < pool->num; i++)
		async_slot_destroy(pool->slots[i]);
	pool->num = 0;
	pool->live = 0;
	pool->want = false;
}
