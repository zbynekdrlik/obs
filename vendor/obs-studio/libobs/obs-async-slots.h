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
 * - the graphics thread makes, grows, remakes and frees the pool in async_tick (async_slots_due and
 *   async_slots_update, inside the graphics context, under async_mutex, like set_async_texture_size);
 *   it polls the fences before a source's upload (async_slots_poll) and uploads from the slot
 *   (async_slot_upload_plane);
 * - the source thread takes a slot in cache_video (async_slots_take, under async_mutex) and writes
 *   the frame into it after the lock. It never calls the graphics API;
 * - a slot's frame is never bfree'd: obs-source.c's async_frame_destroy gives the slot back
 *   (async_slot_return, under async_mutex).
 *
 * A slot is written again only when nothing references its frame (its cache entry is unused, or it
 * is back in the pool) AND the GPU has read it (gpu_done: the graphics thread's poll sets it once the
 * upload's fence signalled). Every other frame keeps the copy: an async filter's output, a frame past
 * the cap or of another layout, D3D11, Metal and GL without buffer storage (there the pool turns
 * itself off at the first frame).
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
 * pinned memory); 8 hold a genlock delay line of 6 plus the frame on screen and one in flight. A
 * frame past them takes the copy, as before obs#171. */
#define ASYNC_SLOTS_MAX 8
/* live slots plus retired ones whose frames are still referenced after a size or format change */
#define ASYNC_SLOTS_CAPACITY 16
/* where each plane starts in a slot: a whole cache line, and a multiple of every texel size */
#define ASYNC_SLOT_PLANE_ALIGN 64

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

	bool want;     /* a take found no free slot: make one more (up to ASYNC_SLOTS_MAX) */
	bool disabled; /* the backend has no upload buffer: every frame takes the copy */

	/* for the log lines */
	uint64_t misses;       /* takes that found no slot (source thread, async_mutex) */
	uint64_t uploads_slot; /* planes uploaded from a slot (graphics thread) */
	uint64_t uploads_copy; /* planes uploaded with gs_texture_set_image (graphics thread) */
};

/* what async_slots_update did, for the caller's log line */
enum async_slots_event {
	ASYNC_SLOTS_GREW = 1,
	ASYNC_SLOTS_RELAYOUT = 2,
	ASYNC_SLOTS_DISABLED = 4,
	ASYNC_SLOTS_FREED = 8,
};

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
 * Under async_mutex, or on the graphics thread: only the graphics thread changes slots[]. */
static inline struct async_slot *async_slot_of(const struct async_slot_pool *pool,
					       const struct obs_source_frame *frame)
{
	for (size_t i = 0; i < pool->num; i++) {
		if (&pool->slots[i]->frame == frame)
			return pool->slots[i];
	}
	return NULL;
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

/* Under async_mutex: the slot's frame is gone (refs 0, or its cache entry was dropped). */
static inline void async_slot_return(struct async_slot *slot)
{
	slot->out = false;
}

/* Graphics thread, under async_mutex, outside the graphics context: whether async_slots_update has
 * work (a new layout, a slot asked for, a retired slot to free). Cheap; called every tick. */
static inline bool async_slots_due(const struct async_slot_pool *pool, enum video_format format, uint32_t width,
				   uint32_t height)
{
	for (size_t i = 0; i < pool->num; i++) {
		if (pool->slots[i]->retired && !pool->slots[i]->out)
			return true;
	}
	if (pool->disabled)
		return false;
	if (format != VIDEO_FORMAT_NONE && width && height &&
	    (format != pool->format || width != pool->width || height != pool->height))
		return true;
	return pool->want && pool->live < ASYNC_SLOTS_MAX && pool->num < ASYNC_SLOTS_CAPACITY;
}

/* Graphics thread, in the graphics context */
static inline struct async_slot *async_slot_create(const struct async_slot_pool *pool)
{
	gs_upload_buffer_t *buffer = gs_upload_buffer_create(pool->size);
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
	slot->size = pool->size;
	slot->frame.format = pool->format;
	slot->frame.width = pool->width;
	slot->frame.height = pool->height;
	for (size_t c = 0; c < MAX_AV_PLANES; c++) {
		if (!pool->linesize[c])
			continue;
		slot->offset[c] = pool->offset[c];
		slot->linesize[c] = pool->linesize[c];
		slot->frame.data[c] = ptr + pool->offset[c];
		slot->frame.linesize[c] = pool->linesize[c];
	}
	os_atomic_set_bool(&slot->gpu_done, true);
	return slot;
}

/* Graphics thread, in the graphics context */
static inline void async_slot_destroy(struct async_slot *slot)
{
	gs_upload_buffer_destroy(slot->buffer);
	bfree(slot);
}

/* The current layout's slots stop being handed out; each is freed once it is back. */
static inline void async_slots_retire(struct async_slot_pool *pool)
{
	for (size_t i = 0; i < pool->num; i++)
		pool->slots[i]->retired = true;
	pool->live = 0;
}

/* Graphics thread, in the graphics context, under async_mutex (async_tick, when async_slots_due):
 * remake the pool for a new layout, free the retired slots that are back, make the slot a take asked
 * for. Returns async_slots_event bits. */
static inline uint32_t async_slots_update(struct async_slot_pool *pool, enum video_format format, uint32_t width,
					  uint32_t height)
{
	uint32_t events = 0;

	if (!pool->disabled && format != VIDEO_FORMAT_NONE && width && height &&
	    (format != pool->format || width != pool->width || height != pool->height)) {
		async_slots_retire(pool);
		pool->format = format;
		pool->width = width;
		pool->height = height;
		/* the first frame of a layout asks for its first slot */
		pool->want = async_slot_layout(format, width, height, pool->offset, pool->linesize, &pool->size);
		events |= ASYNC_SLOTS_RELAYOUT;
	}

	for (size_t i = pool->num; i > 0; i--) {
		struct async_slot *slot = pool->slots[i - 1];
		if (!slot->retired || slot->out)
			continue;
		async_slot_destroy(slot);
		memmove(&pool->slots[i - 1], &pool->slots[i], (pool->num - i) * sizeof(pool->slots[0]));
		pool->num--;
		events |= ASYNC_SLOTS_FREED;
	}

	if (!pool->disabled && pool->want && pool->live < ASYNC_SLOTS_MAX && pool->num < ASYNC_SLOTS_CAPACITY) {
		struct async_slot *slot = async_slot_create(pool);
		if (slot) {
			pool->slots[pool->num++] = slot;
			pool->live++;
			events |= ASYNC_SLOTS_GREW;
		} else {
			/* no upload buffer on this backend (or no memory for one): copy every frame */
			pool->disabled = true;
			async_slots_retire(pool);
			events |= ASYNC_SLOTS_DISABLED;
		}
	}
	pool->want = false;
	return events;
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
 * when the plane is not the slot's (a filter re-pointed it) or the backend refused: the caller then
 * copies it with gs_texture_set_image. */
static inline bool async_slot_upload_plane(struct async_slot *slot, gs_texture_t *tex,
					   const struct obs_source_frame *frame, size_t c)
{
	if (!tex || !slot->linesize[c] || frame->data[c] != slot->ptr + slot->offset[c] ||
	    frame->linesize[c] != slot->linesize[c])
		return false;
	if (!gs_texture_set_image_from_buffer(tex, slot->buffer, slot->offset[c], slot->linesize[c]))
		return false;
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
