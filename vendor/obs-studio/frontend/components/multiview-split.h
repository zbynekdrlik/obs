/* obs#126 (camera-box#1569): split the Multiview's cells over two renders.
 *
 * The #125/#130 gate (render_display, obs-display-budget.h) can only skip or run the whole MV
 * draw callback, so one 35 ms strih render still lands on one program tick. When the full-MV cost
 * is high, Multiview::Render draws only half the cells per render into one persistent texture and
 * blits the whole texture: even scene slots on phase 0, odd slots + the preview big cell on
 * phase 1. The cheap program big cell is drawn on every render. Each cell then refreshes every
 * 2 renders.
 *
 * Pure and dependency-free (C, static inline) so tests/vendored/tests/mv_split_cells_126.rs
 * compiles it as is. */
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* The ~30 fps cell slot the gate already targets (obs_effective_render_divisor). */
#define MV_SPLIT_SLOT_NS 33333333ULL
/* Split above 1/3 of the slot (11.1 ms), join below 1/4 (8.3 ms). The gap is the hysteresis, so a
 * cheap MV (imag: 6.7-10.45 ms) keeps drawing every cell on every render. */
#define MV_SPLIT_ON_NS (MV_SPLIT_SLOT_NS / 3)
#define MV_SPLIT_OFF_NS (MV_SPLIT_SLOT_NS / 4)

/* 1 or 2 parts for the next render, from the full-MV cost EWMA. */
static inline uint32_t mv_split_parts(uint32_t prev_parts, uint64_t full_cost_ewma_ns)
{
	if (prev_parts >= 2)
		return full_cost_ewma_ns < MV_SPLIT_OFF_NS ? 1 : 2;
	return full_cost_ewma_ns > MV_SPLIT_ON_NS ? 2 : 1;
}

/* The full-MV cost of this render: one part = this render, two = this half + the previous half. */
static inline uint64_t mv_split_full_cost(uint32_t parts, uint64_t this_ns, uint64_t prev_part_ns)
{
	return parts >= 2 ? this_ns + prev_part_ns : this_ns;
}

/* EWMA with a 1/8 step; the first sample seeds it. */
static inline uint64_t mv_split_ewma(uint64_t ewma_ns, uint64_t sample_ns)
{
	if (ewma_ns == 0)
		return sample_ns;
	return ewma_ns - ewma_ns / 8 + sample_ns / 8;
}

/* Is scene slot `slot` drawn on this render? A full redraw or one part draws every slot. */
static inline bool mv_split_scene_due(size_t slot, uint32_t phase, uint32_t parts, bool full)
{
	return full || parts < 2 || (uint32_t)(slot % 2) == phase;
}

/* The preview big cell (a full scene re-render in Studio Mode) goes with the odd slots: with n
 * live cells, phase 0 draws ceil(n/2) and phase 1 floor(n/2) + the preview. */
static inline bool mv_split_preview_due(uint32_t phase, uint32_t parts, bool full)
{
	return full || parts < 2 || phase == 1;
}

/* The next render's phase: it alternates while split, and is 0 in one part. */
static inline uint32_t mv_split_next_phase(uint32_t phase, uint32_t parts)
{
	return parts >= 2 ? (phase ^ 1u) : 0;
}
