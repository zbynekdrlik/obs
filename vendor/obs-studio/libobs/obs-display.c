/******************************************************************************
    Copyright (C) 2023 by Lain Bailey <lain@obsproject.com>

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

#include "graphics/vec4.h"
#include "obs.h"
#include "obs-internal.h"
#include "obs-display-budget.h" /* camera-box #293: pure, testable monitoring-skip decision */

bool obs_display_init(struct obs_display *display, const struct gs_init_data *graphics_data)
{
	pthread_mutex_init_value(&display->draw_callbacks_mutex);
	pthread_mutex_init_value(&display->draw_info_mutex);

#if defined(_WIN32)
	/* Conservative test for NVIDIA flickering in multi-GPU setups */
	display->use_clear_workaround = gs_get_adapter_count() > 1 && !gs_can_adapter_fast_clear();
#else
	display->use_clear_workaround = false;
#endif

	if (graphics_data) {
		display->swap = gs_swapchain_create(graphics_data);
		if (!display->swap) {
			blog(LOG_ERROR, "obs_display_init: Failed to "
					"create swap chain");
			return false;
		}

		const uint32_t cx = graphics_data->cx;
		const uint32_t cy = graphics_data->cy;
		display->cx = cx;
		display->cy = cy;
		display->next_cx = cx;
		display->next_cy = cy;
	}

	if (pthread_mutex_init(&display->draw_callbacks_mutex, NULL) != 0) {
		blog(LOG_ERROR, "obs_display_init: Failed to create mutex");
		return false;
	}
	if (pthread_mutex_init(&display->draw_info_mutex, NULL) != 0) {
		blog(LOG_ERROR, "obs_display_init: Failed to create mutex");
		return false;
	}

	display->enabled = true;
	return true;
}

obs_display_t *obs_display_create(const struct gs_init_data *graphics_data, uint32_t background_color)
{
	struct obs_display *display = bzalloc(sizeof(struct obs_display));

	gs_enter_context(obs->video.graphics);

	display->background_color = background_color;

	if (!obs_display_init(display, graphics_data)) {
		obs_display_destroy(display);
		display = NULL;
	} else {
		pthread_mutex_lock(&obs->data.displays_mutex);
		display->prev_next = &obs->data.first_display;
		display->next = obs->data.first_display;
		obs->data.first_display = display;
		if (display->next)
			display->next->prev_next = &display->next;
		pthread_mutex_unlock(&obs->data.displays_mutex);
	}

	gs_leave_context();

	return display;
}

void obs_display_free(obs_display_t *display)
{
	pthread_mutex_destroy(&display->draw_callbacks_mutex);
	pthread_mutex_destroy(&display->draw_info_mutex);
	da_free(display->draw_callbacks);

	if (display->swap) {
		gs_swapchain_destroy(display->swap);
		display->swap = NULL;
	}
}

void obs_display_destroy(obs_display_t *display)
{
	if (display) {
		pthread_mutex_lock(&obs->data.displays_mutex);
		if (display->prev_next)
			*display->prev_next = display->next;
		if (display->next)
			display->next->prev_next = display->prev_next;
		pthread_mutex_unlock(&obs->data.displays_mutex);

		obs_enter_graphics();
		obs_display_free(display);
		obs_leave_graphics();

		bfree(display);
	}
}

void obs_display_resize(obs_display_t *display, uint32_t cx, uint32_t cy)
{
	if (!display)
		return;

	pthread_mutex_lock(&display->draw_info_mutex);

	display->next_cx = cx;
	display->next_cy = cy;

	pthread_mutex_unlock(&display->draw_info_mutex);
}

void obs_display_update_color_space(obs_display_t *display)
{
	if (!display)
		return;

	pthread_mutex_lock(&display->draw_info_mutex);

	display->update_color_space = true;

	pthread_mutex_unlock(&display->draw_info_mutex);
}

void obs_display_add_draw_callback(obs_display_t *display, void (*draw)(void *param, uint32_t cx, uint32_t cy),
				   void *param)
{
	if (!display)
		return;

	struct draw_callback data = {draw, param};

	pthread_mutex_lock(&display->draw_callbacks_mutex);
	da_push_back(display->draw_callbacks, &data);
	pthread_mutex_unlock(&display->draw_callbacks_mutex);
}

void obs_display_remove_draw_callback(obs_display_t *display, void (*draw)(void *param, uint32_t cx, uint32_t cy),
				      void *param)
{
	if (!display)
		return;

	struct draw_callback data = {draw, param};

	pthread_mutex_lock(&display->draw_callbacks_mutex);
	da_erase_item(display->draw_callbacks, &data);
	pthread_mutex_unlock(&display->draw_callbacks_mutex);
}

static inline bool render_display_begin(struct obs_display *display, uint32_t cx, uint32_t cy, bool update_color_space,
					uint64_t *loaded_ns, uint64_t *resized_ns)
{
	struct vec4 clear_color;

	gs_load_swapchain(display->swap);
	/* obs#132: the stall probe's make_current / resize split */
	*loaded_ns = os_gettime_ns();

	if ((display->cx != cx) || (display->cy != cy)) {
		gs_resize(cx, cy);
		display->cx = cx;
		display->cy = cy;
	} else if (update_color_space) {
		gs_update_color_space();
	}
	*resized_ns = os_gettime_ns();

	const bool success = gs_is_present_ready();
	if (success) {
		gs_begin_scene();

		/*
		 * In contrast to OpenGL or Direct3D 11, Metal and Direct3D 12 require the clear color to use linear gamma
		 * as either the load command to clear the render target (Metal) or the explicit clear command seem to operate
		 * on the render target in linear space.
		 *
		 * As OpenGL is implemented via Metal on Apple Silicon Macs and "glClear" has to be emulated via an explicit
		 * render pass that returns the clear color for every fragment, the color becomes subject to automatic sRGB
		 * gamma encoding if the render target uses an sRGB color format.
		 */
#if defined(__APPLE__) && defined(__aarch64__)
		vec4_from_rgba_srgb(&clear_color, display->background_color);
#else
		if (gs_get_color_space() == GS_CS_SRGB)
			vec4_from_rgba(&clear_color, display->background_color);
		else
			vec4_from_rgba_srgb(&clear_color, display->background_color);
#endif
		clear_color.w = 1.0f;

		const bool use_clear_workaround = display->use_clear_workaround;

		uint32_t clear_flags = GS_CLEAR_DEPTH | GS_CLEAR_STENCIL;
		if (!use_clear_workaround)
			clear_flags |= GS_CLEAR_COLOR;
		gs_clear(clear_flags, &clear_color, 1.0f, 0);

		gs_enable_depth_test(false);
		/* gs_enable_blending(false); */
		gs_set_cull_mode(GS_NEITHER);

		gs_ortho(0.0f, (float)cx, 0.0f, (float)cy, -100.0f, 100.0f);
		gs_set_viewport(0, 0, cx, cy);

		if (use_clear_workaround) {
			gs_effect_t *const solid_effect = obs->video.solid_effect;
			gs_effect_set_vec4(gs_effect_get_param_by_name(solid_effect, "color"), &clear_color);
			while (gs_effect_loop(solid_effect, "Solid"))
				gs_draw_sprite(NULL, 0, cx, cy);
		}
	}

	return success;
}

static inline void render_display_end()
{
	gs_end_scene();
}

void render_display(struct obs_display *display)
{
	uint32_t cx, cy;
	bool update_color_space;

	if (!display || !display->enabled)
		return;

	/* camera-box #278: ADAPTIVE budget-based skip for a heavy monitoring display, BEFORE
	 * render_display_begin(). render_display() runs on the SINGLE graphics thread for ALL
	 * displays sequentially AFTER output_frames(); a heavy monitoring render there pushes
	 * the tick past the frame deadline → the NEXT program frame starts late → renderSkip.
	 * render_divisor>1 marks a throttleable monitoring display (the built-in Multiview
	 * projector, set to 2; 0/1 = program output + preview = NEVER throttled). #276 skipped
	 * it every-other-frame, but a SINGLE 4-live-cam multiview render (~18-23ms) alone
	 * exceeds the 16.6ms 60fps budget, so even every other frame the rendered frames overran
	 * → ~29% program renderSkip (rig-measured). So instead, render a monitoring display ONLY
	 * when its measured cost (render_ewma_ns) fits the budget REMAINING after the program has
	 * already rendered this tick: skip when elapsed-this-tick + this display's EWMA render
	 * time would exceed 90% of the frame interval. Skipping HERE (before begin) costs
	 * ~nothing — no gs_load_swapchain, no gs_clear, no gs_present — and leaves the last
	 * presented frame on screen, so there is no flicker. ewma==0 (not yet warmed) → render
	 * once to measure (never starved to 0). Result: the program renders 60fps with ~0
	 * renderSkip no matter how heavy the monitoring display is; the monitoring display
	 * self-throttles to whatever slack is left.
	 *
	 * #293 (regression of #278): a SINGLE 4-live-cam multiview render (~18-23ms) ALONE exceeds
	 * the budget every tick, so the skip fired on EVERY tick and the strih Multiview FROZE
	 * solid for a whole live event. The skip now has an anti-starvation floor
	 * (obs_display_should_skip(), obs-display-budget.h): an over-budget monitoring display is
	 * skipped at most OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS ticks in a row; the (K+1)-th over-budget
	 * tick is FORCED to render (and the per-display skip counter resets after the draw, below).
	 * So the Multiview throttles to a reduced-but-NONZERO cadence (~15fps at K=3) instead of
	 * freezing — decouple, not disable (the multiview-must-not-affect-program rule).
	 *
	 * #756 (imag-nb live finding): the budget gate above is SOFT — a monitoring display cheap
	 * enough to always fit under the remaining budget (imag's Multiview: ~6.7-10.45ms EWMA
	 * under a ~15ms budget) is NEVER actually throttled by it, even though render_divisor
	 * marks it for 1/divisor cadence. render_frame_counter is a hard per-instance tick
	 * counter, incremented every tick this display is throttleable (regardless of
	 * skip/render outcome); obs_display_should_skip() uses it to ALWAYS skip a
	 * cadence-ineligible tick regardless of cost/budget, closing that gap while the
	 * existing budget-based over-budget throttle (and its #293 floor) still applies on top,
	 * on the cadence-eligible ticks.
	 *
	 * obs#130 (camera-box#1569, strih E2E under full load): gating only the Multiview was not
	 * enough. The main window's Studio Mode preview + program displays rendered and swapped on
	 * every tick (displays=20-34 ms on top of output=6-19 ms on a 33 ms tick), so the program
	 * still lagged. Owner rule: only the program path into the stream is lossless; every
	 * display is a branch that lowers its rate. So EVERY display goes through the gate below;
	 * a display with render_divisor <= 1 uses effective divisor 1 (no cadence skip, only the
	 * budget and the fps floor). And at most ONE over-budget (floor-forced) render per tick
	 * across all displays (obs_display_floor_defer, the token obs->video.display_forced_tick_ns),
	 * so the floors of several displays never fire on the same tick. */
	const uint64_t interval = obs->video.video_frame_interval_ns;
	const uint64_t tick_start = obs->video.graphics_frame_start_ns;
	const uint64_t ewma = display->render_ewma_ns;
	uint32_t effective_divisor = display->render_divisor;
	if (effective_divisor < 1)
		effective_divisor = 1; /* obs#130: a main-window display or a projector */
	if (display->render_divisor > 1) {
		display->render_frame_counter++;
		/* camera-box #776: the frontend's divisor (2, OBSProjector.cpp) is calibrated for
		 * 60fps-class canvases (60/2 = 30fps multiview cells). On a 30fps canvas the SAME
		 * constant halves the multiview to a visibly choppy 15fps while the budget gate
		 * below shows real headroom (strih: ~15ms free of the ~30ms budget; user-caught
		 * 2026-07-15). Treat the frontend's value as the throttleable-display MARKER plus
		 * an UPPER BOUND, and derive the EFFECTIVE divisor from the canvas rate targeting
		 * ~30fps cells: round(33.3ms / frame_interval), clamped to [1, frontend divisor].
		 * 60fps canvas -> 2 (imag, unchanged); 30fps canvas -> 1 (multiview renders every
		 * tick). An effective divisor of 1 stays budget-gated (obs-display-budget.h #776):
		 * the program always has priority on a tight tick, and the #293 anti-starvation
		 * floor still applies. */
		if (interval != 0) {
			const uint64_t target_cell_interval_ns = 33333333; /* ~30fps cells */
			uint32_t derived = (uint32_t)((target_cell_interval_ns + interval / 2) / interval);
			if (derived < 1)
				derived = 1;
			if (derived < effective_divisor)
				effective_divisor = derived;
		}
		/* camera-box #771: MV fps observability. Maintain a ~5s window counting the ACTUAL
		 * renders of this throttleable projector and emit its measured cadence so operators +
		 * drift-guard + the E2E preflight can SEE the multiview fps and alarm on a collapse
		 * (the user's binding "multiview musí byť plynulé a merané" requirement). This runs
		 * BEFORE the skip decision below, so the line still emits during a stall — exactly when
		 * the fps has collapsed and must be visible. render_audit_render_count is bumped after a
		 * real render further down; the floor here is the SAME pure obs_multiview_floor_fps()
		 * the E2E gate + drift-guard apply. */
		{
			const uint64_t audit_now = os_gettime_ns();
			if (display->render_audit_window_start_ns == 0)
				display->render_audit_window_start_ns = audit_now;
			/* camera-box #1260: accumulate this tick's PRE-MV elapsed (graphics-thread ns
			 * consumed before this display this tick: tick_sources + output_frames + earlier
			 * displays -- the SAME `elapsed` the budget gate below tests against `budget`) for
			 * the windowed mean/max printed at emit. Runs every tick this display is
			 * throttleable, BEFORE the skip decision; REPORT-ONLY, never touches the skip. */
			const uint64_t pre_mv_ns = (audit_now > tick_start) ? (audit_now - tick_start) : 0;
			display->render_audit_pre_mv_sum_ns += pre_mv_ns;
			if (pre_mv_ns > display->render_audit_pre_mv_max_ns)
				display->render_audit_pre_mv_max_ns = pre_mv_ns;
			display->render_audit_tick_count++;
			const uint64_t audit_elapsed = audit_now - display->render_audit_window_start_ns;
			if (audit_elapsed >= MULTIVIEW_AUDIT_WINDOW_NS) {
				const double win_s = (double)audit_elapsed / 1000000000.0;
				const double rendered_fps = (double)display->render_audit_render_count / win_s;
				const double canvas_fps = (interval != 0) ? 1000000000.0 / (double)interval : 0.0;
				const double target_fps =
					(effective_divisor != 0) ? canvas_fps / (double)effective_divisor : canvas_fps;
				/* #776: floor tracks the effective TARGET (canvas/effective_divisor), not
				 * canvas/2 -- a 30fps-canvas box renders MV at divisor 1 = 30fps, so a
				 * canvas/2 floor (13) would be half the real target.
				 * #1212: the floor is area-independent (the issue-1110 4K report-only
				 * sentinel is retired) -- a 4K MV holds median 30fps, so it floors at 28
				 * like any other; the bursty-sample tolerance now lives in the gate. The
				 * cx=/cy= fields stay on the printed line below for observability. */
				/* obs#125: the gate may throttle the MV down to the rate its fps floor
				 * guarantees (canvas / (max skips + 1), ~15 fps), so the line's floor is that
				 * guaranteed rate's floor whenever it is below the target (strih: 15 -> 13).
				 * camera-box's consumers classify rendered_fps against this floor= value. */
				const double guaranteed_fps =
					obs_display_guaranteed_fps(canvas_fps, obs_display_max_consecutive_skips(interval));
				const double target_floor_fps = obs_multiview_floor_fps(target_fps);
				const double guaranteed_floor_fps = obs_multiview_floor_fps(guaranteed_fps);
				const double floor_fps =
					guaranteed_floor_fps < target_floor_fps ? guaranteed_floor_fps : target_floor_fps;
				/* camera-box #1260: budget-gate PHASE split. pre_mv_ms (window mean) +
				 * pre_mv_max_ms are the graphics-thread ns consumed BEFORE this display each
				 * tick; mv_ewma_ms is this display's own render-cost EWMA; budget_ms is the
				 * 90%-of-interval the skip gate tests `pre_mv + ewma` against. Together they
				 * show WHICH phase eats the budget (a rendered_fps below floor with pre_mv
				 * already near budget = a heavy pre-MV phase, not the MV), closing the
				 * profiling gap `rendered_fps` alone left. mv_audit.rs ignores unknown keys, so
				 * this is an APPEND-only line change. */
				const double pre_mv_ms =
					(display->render_audit_tick_count != 0)
						? ((double)display->render_audit_pre_mv_sum_ns /
						   (double)display->render_audit_tick_count) /
							  1000000.0
						: 0.0;
				const double pre_mv_max_ms = (double)display->render_audit_pre_mv_max_ns / 1000000.0;
				const double mv_ewma_ms = (double)ewma / 1000000.0;
				const double budget_ms = (double)obs_display_mv_budget_ns(interval) / 1000000.0;
				/* obs#125: the peak the gate adds to the EWMA, APPEND-only (mv_peak_ms) */
				const double mv_peak_ms = (double)display->render_peak_ns / 1000000.0;
				/* camera-box #1260 lever (1): per-cell MV instrumentation, APPEND-only.
				 * cell_ms is the window MEAN of the per-render sum of EVERY timed draw --
				 * the scene cells AND the preview/program big cells AND the labels (the
				 * frontend times them all via obs_display_report_multiview_cells); it is
				 * directly comparable to mv_ewma_ms, so `mv_ewma_ms - mv_cell_ms` is the
				 * UNtimed tail (begin/clear/region-setup + present/GPU-sync), NOT a fat
				 * preview re-render. top1/top2 are the two fattest timed items of the
				 * window's worst render (name already sanitized to be whitespace/`:`-free;
				 * "preview"/"program"/"labels" for the non-cell items); "-" when no draws
				 * were reported this window. mv_cells counts SCENE cells only. REPORT-ONLY. */
				const double cell_ms =
					(display->render_audit_cell_render_count != 0)
						? ((double)display->render_audit_cell_sum_ns /
						   (double)display->render_audit_cell_render_count) /
							  1000000.0
						: 0.0;
				const double cell_max_ms = (double)display->render_audit_cell_max_ns / 1000000.0;
				const double top1_ms = (double)display->render_audit_top1_ns / 1000000.0;
				const double top2_ms = (double)display->render_audit_top2_ns / 1000000.0;
				const char *top1_name =
					display->render_audit_top1_name[0] ? display->render_audit_top1_name : "-";
				const char *top2_name =
					display->render_audit_top2_name[0] ? display->render_audit_top2_name : "-";
				blog(LOG_INFO,
				     "multiview-audit: monitor=%u divisor=%u rendered_fps=%.1f target=%.0f floor=%.1f cx=%u cy=%u pre_mv_ms=%.2f pre_mv_max_ms=%.2f mv_ewma_ms=%.2f budget_ms=%.2f mv_cells=%u mv_cell_ms=%.2f mv_cell_max_ms=%.2f mv_top1=%s:%.2f mv_top2=%s:%.2f"
				     " mv_peak_ms=%.2f"
				     " mv_deferred=%u",
				     display->render_audit_id, effective_divisor, rendered_fps, target_fps, floor_fps,
				     display->cx, display->cy, pre_mv_ms, pre_mv_max_ms, mv_ewma_ms, budget_ms,
				     display->render_audit_cell_count, cell_ms, cell_max_ms, top1_name, top1_ms, top2_name,
				     top2_ms, mv_peak_ms, display->render_audit_defer_count);
				display->render_audit_defer_count = 0;
				display->render_audit_window_start_ns = audit_now;
				display->render_audit_render_count = 0;
				display->render_audit_pre_mv_sum_ns = 0;
				display->render_audit_pre_mv_max_ns = 0;
				display->render_audit_tick_count = 0;
				display->render_audit_cell_sum_ns = 0;
				display->render_audit_cell_max_ns = 0;
				display->render_audit_cell_render_count = 0;
				display->render_audit_cell_count = 0;
				display->render_audit_top1_ns = 0;
				display->render_audit_top2_ns = 0;
				display->render_audit_top1_name[0] = '\0';
				display->render_audit_top2_name[0] = '\0';
			}
		}
	} else {
		/* obs#130: the display-audit line, every ~5 s per gated non-MV display (the main
		 * window's preview/program, any projector): its real render rate, the floor-forced
		 * renders it deferred, its cost and the time used before it this tick. Runs before the
		 * skip decision, so it emits during a stall too. gate_audit_id is assigned here, on the
		 * graphics thread, the only thread that renders displays. REPORT-ONLY. */
		if (display->gate_audit_id == 0) {
			static uint32_t next_gate_audit_id;
			display->gate_audit_id = ++next_gate_audit_id;
		}
		const uint64_t audit_now = os_gettime_ns();
		if (display->render_audit_window_start_ns == 0)
			display->render_audit_window_start_ns = audit_now;
		const uint64_t pre_ns = (audit_now > tick_start) ? (audit_now - tick_start) : 0;
		display->render_audit_pre_mv_sum_ns += pre_ns;
		if (pre_ns > display->render_audit_pre_mv_max_ns)
			display->render_audit_pre_mv_max_ns = pre_ns;
		display->render_audit_tick_count++;
		const uint64_t audit_elapsed = audit_now - display->render_audit_window_start_ns;
		if (audit_elapsed >= MULTIVIEW_AUDIT_WINDOW_NS) {
			const double win_s = (double)audit_elapsed / 1000000000.0;
			const double canvas_fps = (interval != 0) ? 1000000000.0 / (double)interval : 0.0;
			const uint32_t max_skips = obs_display_max_consecutive_skips(interval);
			const double pre_ms = (display->render_audit_tick_count != 0)
						      ? ((double)display->render_audit_pre_mv_sum_ns /
							 (double)display->render_audit_tick_count) /
								1000000.0
						      : 0.0;
			blog(LOG_INFO,
			     "display-audit: id=%u cx=%u cy=%u vsync=%d rendered_fps=%.1f canvas_fps=%.0f floor_fps=%.1f min_fps=%.1f pre_ms=%.2f pre_max_ms=%.2f ewma_ms=%.2f peak_ms=%.2f budget_ms=%.2f deferred=%u",
			     display->gate_audit_id, display->cx, display->cy, display->vsync ? 1 : 0,
			     (double)display->render_audit_render_count / win_s, canvas_fps,
			     obs_display_guaranteed_fps(canvas_fps, max_skips),
			     obs_display_guaranteed_fps(canvas_fps, obs_display_hard_max_skips(max_skips)), pre_ms,
			     (double)display->render_audit_pre_mv_max_ns / 1000000.0,
			     (double)display->render_ewma_ns / 1000000.0, (double)display->render_peak_ns / 1000000.0,
			     (double)obs_display_mv_budget_ns(interval) / 1000000.0,
			     display->render_audit_defer_count);
			display->render_audit_window_start_ns = audit_now;
			display->render_audit_render_count = 0;
			display->render_audit_pre_mv_sum_ns = 0;
			display->render_audit_pre_mv_max_ns = 0;
			display->render_audit_tick_count = 0;
			display->render_audit_defer_count = 0;
		}
	}
	/* obs#130: a vsync display (OBSProjector: the fullscreen program projector, imag's HDMI
	 * IMAG projection) IS a program picture for the audience, not monitoring: never gated. */
	if (!display->vsync && ewma != 0 && interval != 0 && tick_start != 0) {
		const uint64_t now = os_gettime_ns();
		const uint64_t elapsed = (now > tick_start) ? (now - tick_start) : 0;
		/* obs#125: cost = max(EWMA, recent peak), a 70 % budget, an fps-based floor
		 * (>= ~15 fps) that beats the cadence skip (obs-display-budget.h) */
		const uint64_t cost = obs_display_mv_cost_ns(ewma, display->render_peak_ns);
		const uint64_t budget = obs_display_mv_budget_ns(interval);
		const uint32_t max_skips = obs_display_max_consecutive_skips(interval);
		if (obs_display_should_skip_k(effective_divisor, display->render_frame_counter, cost, elapsed,
					      budget, display->render_consecutive_skips, max_skips)) {
			display->render_consecutive_skips++;
			return;
		}
		/* obs#130: one floor-forced render per tick, and none that would overrun the tick,
		 * below the hard cap */
		const bool forced_taken = obs->video.display_forced_tick_ns == tick_start;
		if (obs_display_floor_defer(cost, elapsed, budget, interval, display->render_consecutive_skips, max_skips,
					    forced_taken)) {
			display->render_consecutive_skips++;
			display->render_audit_defer_count++;
			return;
		}
		if (elapsed + cost > budget)
			obs->video.display_forced_tick_ns = tick_start;
	}

	/* -------------------------------------------- */

	pthread_mutex_lock(&display->draw_info_mutex);

	cx = display->next_cx;
	cy = display->next_cy;
	update_color_space = display->update_color_space;

	display->update_color_space = false;

	pthread_mutex_unlock(&display->draw_info_mutex);

	/* -------------------------------------------- */

	/* camera-box #278: time the actual draw of a display so the budget gate above can
	 * predict the next frame's cost. obs#130: every display, not only the Multiview. */
	const uint64_t render_begin_ns = os_gettime_ns();

	uint64_t loaded_ns = render_begin_ns, resized_ns = render_begin_ns, drawn_ns = 0;
	if (render_display_begin(display, cx, cy, update_color_space, &loaded_ns, &resized_ns)) {
		GS_DEBUG_MARKER_BEGIN(GS_DEBUG_COLOR_DISPLAY, "obs_display");

		pthread_mutex_lock(&display->draw_callbacks_mutex);

		for (size_t i = 0; i < display->draw_callbacks.num; i++) {
			struct draw_callback *callback;
			callback = display->draw_callbacks.array + i;

			callback->draw(callback->param, cx, cy);
		}

		pthread_mutex_unlock(&display->draw_callbacks_mutex);

		render_display_end();

		GS_DEBUG_MARKER_END();

		/* camera-box #1107: arm this display's present-vsync mode immediately before the
		 * swap. Re-armed every tick per display on the single graphics thread (no race) →
		 * the device-level flag is per-display-correct even across swapchain recreation. */
		drawn_ns = os_gettime_ns();
		gs_present_vsync(display->vsync);
		gs_present();

		/* camera-box #278: update this display's render-cost EWMA (α=1/4) from the draw we
		 * just did — only after a real render (begin returned true); obs#130: every display.
		 * prev==0 (cold) seeds with the first measurement. */
		{
			const uint64_t dur = os_gettime_ns() - render_begin_ns;
			const uint64_t prev = display->render_ewma_ns;
			display->render_ewma_ns = prev ? (prev * 3 + dur) / 4 : dur;
			display->render_peak_ns = obs_display_mv_peak_update(display->render_peak_ns, dur);
			/* #293: a real render clears the skip run so the anti-starvation floor
			 * counts only CONSECUTIVE skips. */
			display->render_consecutive_skips = 0;
			/* camera-box #771: count this real render toward the projector's audit window
			 * (the multiview-audit line above divides this by the window seconds). */
			display->render_audit_render_count++;
		}
	}

	/* obs#132: hand this display's call split to the stall probe (the slowest one per iteration
	 * is kept). A display whose present was not ready drew and swapped nothing. */
	{
		const uint64_t end_ns = drawn_ns ? os_gettime_ns() : resized_ns;
		/* only the Multiview sets a render divisor (OBSProjector.cpp, mv-gate.md) */
		const uint64_t probe_id =
			display->render_divisor > 1 ? (OBS_DISPLAY_PROBE_MV | display->render_audit_id) : display->gate_audit_id;
		obs_display_probe_note(&obs->video.display_probe, probe_id, render_begin_ns, loaded_ns, resized_ns,
				       drawn_ns ? drawn_ns : resized_ns, end_ns);
	}
}

void obs_display_set_enabled(obs_display_t *display, bool enable)
{
	if (display)
		display->enabled = enable;
}

bool obs_display_enabled(obs_display_t *display)
{
	return display ? display->enabled : false;
}

void obs_display_set_background_color(obs_display_t *display, uint32_t color)
{
	if (display)
		display->background_color = color;
}

/* camera-box #278: mark a display as a THROTTLEABLE monitoring surface. divisor <= 1
 * renders every frame (default — program output + preview); divisor > 1 enables the
 * adaptive budget-based skip in render_display() (the value itself is just the
 * >1 marker now — the #278 gate is driven by the display's measured EWMA render cost vs
 * the remaining frame budget, not a fixed every-Nth cadence). Used by the frontend to cap
 * the heavy built-in Multiview projector (set to 2) so monitoring never steals the
 * program-output render budget at 60fps. Unguarded single write (set once at display
 * create from the Qt thread), mirroring obs_display_set_background_color; the graphics
 * thread reads it. */
void obs_display_set_render_divisor(obs_display_t *display, uint32_t divisor)
{
	if (display) {
		display->render_divisor = divisor;
		/* camera-box #771: assign a stable per-projector audit id the first time this
		 * display becomes a throttleable monitoring surface, so its multiview-audit line
		 * carries a stable monitor=N across the run. A SHARED monotonic counter (the
		 * OPPOSITE of the per-instance cadence counters — an audit id MUST be distinct per
		 * projector), set-once from the Qt create thread exactly like render_divisor.
		 * CONCURRENCY (review): `++next_audit_id` is a shared read-modify-write, NOT
		 * atomic. This is safe ONLY because projectors are created SERIALLY on the single
		 * Qt UI thread (the same single-writer assumption render_divisor's own store relies
		 * on). If OBS ever created displays from multiple threads concurrently, two could
		 * race to the same id and log a duplicate monitor=N — it would never corrupt memory
		 * or affect the program render, only make two audit lines ambiguous. */
		if (divisor > 1 && display->render_audit_id == 0) {
			static uint32_t next_audit_id;
			display->render_audit_id = ++next_audit_id;
		}
	}
}

/* camera-box #1107: mark this display's present as vsync'd (tear-free, eglSwapInterval 1 on the
 * EGL winsys) or not. Set once from the Qt create thread (OBSProjector, for the fullscreen
 * program projector only), read + armed on the graphics thread — same single-writer discipline
 * as obs_display_set_render_divisor above. */
void obs_display_set_vsync(obs_display_t *display, bool vsync)
{
	if (!display)
		return;

	/* camera-box #1146: one-shot-on-change observability of the #1107 present-vsync
	 * decision. The #1107 EGL present logs only on eglSwapInterval FAILURE, never the
	 * armed state, so nothing (operator, drift-guard, the E2E [0/8] preflight) could
	 * confirm from the OBS log whether the fullscreen program projector actually
	 * presents tear-free. Log here - the single source of truth for the per-display
	 * decision (called ONLY from OBSProjector.cpp) - but ONLY when the flag actually
	 * changes: the program projector emits exactly one `ARMED` line at open, the
	 * multiview (flag stays at its false default) emits nothing, and the hot per-tick
	 * gs_present_vsync() arm in render_display() is untouched (no per-frame spam). */
	const bool changed = display->vsync != vsync;
	display->vsync = vsync;
	if (changed)
		blog(LOG_INFO,
		     "projector-vsync: present-vsync %s (GL/EGL swap interval %d; no-op on D3D11)",
		     vsync ? "ARMED" : "cleared", vsync ? 1 : 0);
}

/* camera-box #1260 lever (1): copy a scene name into a bounded audit-line buffer, replacing every
 * character OUTSIDE printable ASCII (anything <= ' ', anything >= 0x7f, plus '=' and ':') with '_'.
 * This is the SINGLE place cell names are sanitized (the frontend passes the raw obs_source_get_name),
 * so the emitted mv_top1=name:ms / mv_top2=name:ms tokens are always parseable. The ASCII-only clamp
 * is load-bearing, not cosmetic: the multiview-audit line is documented pure-ASCII (the downstream
 * read path does a LOSSLESS high-byte strip, scripts/lib/mv-fps-health.sh + the #1258/#1262 byte-
 * safety harness), a torn multibyte tail at the 63-char cap would make the whole OBS log invalid
 * UTF-8 for mv-fps-gate's read_to_string, and a Unicode-whitespace byte (NBSP C2 A0, U+2028, ...)
 * would slip past a `<= ' '` test yet still split under Rust's split_whitespace() — clamping every
 * byte >= 0x7f to '_' closes all three. dst_cap includes the NUL. NULL src -> empty string. */
static void obs_audit_copy_cell_name(char *dst, size_t dst_cap, const char *src)
{
	if (!dst || dst_cap == 0)
		return;
	if (!src) {
		dst[0] = '\0';
		return;
	}
	size_t i = 0;
	for (; src[i] && i < dst_cap - 1; i++) {
		unsigned char c = (unsigned char)src[i];
		dst[i] = (c <= ' ' || c >= 0x7f || c == '=' || c == ':') ? '_' : (char)c;
	}
	dst[i] = '\0';
}

/* camera-box #1260 lever (1): fold ONE multiview render's per-cell CPU-timing aggregate into this
 * display's #771 audit window. Called ONCE per real multiview render by the frontend draw callback
 * (OBSProjector, after Multiview::Render), on the graphics thread — the SAME single-writer thread
 * that reads/emits/resets the audit window in render_display(), so no locks (same discipline as
 * the render_audit_* fields, obs-internal.h). No-op for a non-throttleable display (render_divisor
 * <= 1) which has no audit window. REPORT-ONLY: it never touches obs_display_should_skip; it only
 * feeds the logged line. top1/top2 are kept together from the render with the largest per-render
 * cell sum, so they always describe the SAME (worst) render's two fattest cells. */
void obs_display_report_multiview_cells(obs_display_t *display, uint32_t cells, uint64_t cell_sum_ns,
					uint64_t top1_ns, const char *top1_name, uint64_t top2_ns,
					const char *top2_name)
{
	if (!display || display->render_divisor <= 1)
		return;

	display->render_audit_cell_sum_ns += cell_sum_ns;
	display->render_audit_cell_render_count++;
	display->render_audit_cell_count = cells;

	if (cell_sum_ns > display->render_audit_cell_max_ns) {
		display->render_audit_cell_max_ns = cell_sum_ns;
		display->render_audit_top1_ns = top1_ns;
		display->render_audit_top2_ns = top2_ns;
		obs_audit_copy_cell_name(display->render_audit_top1_name, sizeof(display->render_audit_top1_name),
					 top1_name);
		obs_audit_copy_cell_name(display->render_audit_top2_name, sizeof(display->render_audit_top2_name),
					 top2_name);
	}
}

void obs_display_size(obs_display_t *display, uint32_t *width, uint32_t *height)
{
	*width = 0;
	*height = 0;

	if (display) {
		pthread_mutex_lock(&display->draw_info_mutex);

		*width = display->cx;
		*height = display->cy;

		pthread_mutex_unlock(&display->draw_info_mutex);
	}
}
