/*
 * camera-box #278/#293/#756 — pure, OBS-dependency-free skip decision for the
 * budget+cadence monitoring-display throttle in render_display() (obs-display.c).
 *
 * Extracted into its own header (no libobs deps — only <stdbool.h>/<stdint.h>) so the
 * exact decision the production graphics thread uses is directly unit-testable from a
 * standalone C harness (tests/obs_display_budget.rs compiles + runs this header), instead
 * of being buried inline in render_display() where it cannot be exercised without the whole
 * OBS core.
 *
 * #278 decoupled the heavy strih Multiview projector from the 60fps program render by
 * skipping a throttleable monitoring display (render_divisor > 1) whenever its measured
 * render cost would not fit the budget remaining after the program rendered this tick.
 *
 * #293 (regression of #278): a SINGLE 4-live-cam Multiview render (~18-23ms) ALONE exceeds
 * the ~15ms budget (90% of a 60fps interval), so `elapsed + ewma > budget` was true on
 * EVERY tick -> the Multiview was skipped FOREVER -> it FROZE solid for a whole live event.
 * The decouple must THROTTLE the monitoring display, NEVER disable it (the
 * multiview-must-not-affect-program rule = decouple, not freeze; the program render,
 * render_divisor <= 1, is always left untouched).
 *
 * #293 GREEN: an over-budget monitoring display is skipped at most
 * OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS ticks in a row; the next over-budget tick is FORCED to
 * render (and render_display() resets the per-display skip counter), so the Multiview throttles
 * to a reduced-but-NONZERO cadence (~15fps at a 60fps tick for K=3) instead of freezing.
 *
 * #756 (imag-nb live finding, 2026-07-15): the #278/#293 budget gate above is SOFT — it only
 * skips when the display's measured cost does not fit the remaining per-tick budget. On imag
 * the Multiview render (~6.7-10.45ms EWMA) fit comfortably under the ~15ms (90%) budget on
 * nearly every tick (elapsed-before-MV ~3.6ms + ewma ~6.7-10.45ms <= 15ms), so the adaptive
 * gate almost never fired and the Multiview rendered EVERY tick at full 60fps — render_divisor
 * was correctly set to 2 (confirmed live: `nm -D -u` on the deployed frontend has the symbol,
 * OBSProjector.cpp unconditionally calls obs_display_set_render_divisor(GetDisplay(), 2) for
 * every Multiview projector) but never actually halved the render cost, because nothing
 * enforced the halving when the display was cheap enough to always fit under budget.
 *
 * #756 GREEN adds a HARD CADENCE FLOOR, layered on top of (never replacing) the budget gate:
 * a throttleable display ALWAYS skips on a tick whose frame_counter is not a multiple of
 * render_divisor — regardless of measured cost or budget headroom — guaranteeing a genuine
 * 1/render_divisor cadence cap even for an always-cheap display. The existing budget-based
 * over-budget throttle (and its #293 anti-starvation floor) still applies on the
 * cadence-eligible ticks, so a genuinely heavy display keeps its never-freezes guarantee too.
 */

#pragma once

#include <stdbool.h>
#include <stdint.h>

/*
 * Liveness floor (#293): the maximum number of CONSECUTIVE ticks an over-budget monitoring
 * display may be skipped. After this many skips in a row the next tick is FORCED to render
 * (and the caller resets the per-display skip counter), so a heavy monitoring display renders
 * at >= 1/(K+1) of the tick rate (K=3 -> >= 15fps at a 60fps tick) instead of 0fps, while the
 * program render is never touched on the skipped ticks.
 */
#define OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS 3u

/*
 * Returns true iff this display should be SKIPPED (not rendered) this tick.
 *
 *   render_divisor      0/1 = program output + preview (NEVER throttled); >1 = throttleable
 *                       monitoring display (the Multiview projector, set to 2).
 *   frame_counter       (#756) this display's own per-instance tick counter, incremented every
 *                       tick BEFORE this call (mirrors the pre-#278 `#276` per-instance
 *                       counter). Used ONLY for the hard cadence floor below; irrelevant when
 *                       render_divisor <= 1.
 *   ewma_ns             EWMA of this display's measured render cost (0 = not warmed up yet).
 *   elapsed_ns          ns already consumed on the graphics thread this tick before this
 *                       display (the program + earlier displays have already rendered).
 *   budget_ns           ns of frame budget that may be used this tick (90% of the interval).
 *   consecutive_skips   how many ticks IN A ROW this display has already been skipped (for ANY
 *                       reason — cadence-forced or budget-forced; both count towards the #293
 *                       anti-starvation cap so the never-freezes guarantee holds regardless of
 *                       skip cause).
 *
 * Guarantees:
 *   - render_divisor <= 1  -> never skip (the program is sacred, always renders).
 *   - ewma_ns == 0         -> never skip (render once to measure; never pre-starved to 0),
 *                             EVEN on a cadence-ineligible frame_counter — a display must be
 *                             measured at least once before either gate throttles it.
 *   - (#756) cadence floor -> once warmed up, ALWAYS skip when
 *                             `frame_counter % render_divisor != 0`, regardless of cost or
 *                             budget — a hard 1/render_divisor cap that the soft budget gate
 *                             alone cannot provide for an always-cheap display.
 *   - fits the budget      -> never skip (on a cadence-eligible tick, genuine slack remains).
 *   - over budget          -> skip, BUT only while it has not yet been skipped K times in a
 *                             row; the (K+1)-th over-budget tick renders (no permanent freeze).
 */
static inline bool obs_display_should_skip(uint32_t render_divisor, uint32_t frame_counter,
					   uint64_t ewma_ns, uint64_t elapsed_ns,
					   uint64_t budget_ns, uint32_t consecutive_skips)
{
	if (render_divisor < 1) /* program output + preview (divisor 0): never throttled */
		return false;
	if (ewma_ns == 0) /* not warmed up: render once to measure its cost */
		return false;

	/* #756 hard cadence floor: a throttleable, already-warmed display ALWAYS skips on a
	 * tick whose frame_counter is not a multiple of render_divisor -- regardless of
	 * measured cost or remaining budget. Without this, a display cheap enough to always
	 * fit under budget (the imag Multiview's live behavior) is never actually throttled by
	 * the soft budget gate below, defeating the render_divisor marker entirely.
	 *
	 * #776: an EFFECTIVE divisor of 1 (a 30fps canvas deriving cadence-uncapped multiview
	 * cells -- see render_display()'s canvas-rate derivation) means NO cadence skipping,
	 * but the display is STILL a monitoring display: the budget gate + #293 floor below
	 * keep applying, so the program always has priority on a tight tick. The old
	 * `<= 1 -> never throttled` early-return wrongly disabled the budget brake for that
	 * case; only divisor 0 (program/preview, never routed here by render_display()'s own
	 * `render_divisor > 1` guard anyway) is exempt. */
	if (render_divisor > 1 && (frame_counter % render_divisor) != 0)
		return true;

	if (elapsed_ns + ewma_ns <= budget_ns) /* fits the remaining budget this tick: render */
		return false;

	/* over budget: skip — but NEVER starve (#293). Skip only while it has not yet been
	 * skipped K ticks in a row; the (K+1)-th over-budget tick renders, so the heavy
	 * Multiview keeps updating at >= 1/(K+1) of the tick rate and can never freeze solid. */
	return consecutive_skips < OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS;
}

/*
 * obs#125 (camera-box#1569, strih-snv 1.12.2026) -- the Multiview projector never delays the
 * program tick; it lowers its fps instead (owner rule 1.12: ~15 fps is fine, a few fps is not).
 *
 * On strih's 30 fps canvas the effective divisor is 1, so only the budget gate throttles the MV.
 * Under obs_display_should_skip() with a 90 % budget, pre_mv ~7 ms + an MV EWMA of ~22 ms = 29 ms
 * fit, so the MV rendered every tick. Its ~35 ms spikes then pushed the program 5-6 ms past its
 * deadline, and every JXS input dropped a frame every ~3-4 min. The EWMA (alpha 1/4) hides the
 * spikes, and a tick-count floor of 3 means 7.5 fps on a 30 fps canvas. So render_display() gates
 * the projector with these pieces:
 *   - the cost is max(EWMA, a decaying recent PEAK of the display's own render ns);
 *   - the budget is 70 % of the interval, which keeps the program a real margin;
 *   - the floor counts skips per canvas rate: at most round(66.7 ms / interval) - 1 skips in a row
 *     (at least 1): >= 15 fps on a 30 or 60 fps canvas (1 / 3 skips, 60 fps as before), and
 *     canvas / 2 below 30 fps (12.5 fps at 25), never a few fps;
 *   - the floor beats the cadence skip and the budget, so a skip run never passes it. The
 *     trade-off (owner rule: ~15 fps is fine): a forced render still costs what it costs, and a
 *     35 ms spike on a 33 ms tick runs that one tick late. The tick after it is always MV-free.
 * On strih the MV then renders on every other tick: each MV-free tick absorbs a spike's overrun.
 * The aux senders (obs_aux_render_should_skip / obs_aux_sender_should_skip_excluding, obs.c) keep
 * obs_display_should_skip() unchanged.
 */
#define OBS_DISPLAY_MV_BUDGET_PCT 70u
#define OBS_DISPLAY_MV_FLOOR_PERIOD_NS 66666667ULL /* 15 fps */

static inline uint64_t obs_display_mv_budget_ns(uint64_t interval_ns)
{
	return interval_ns * OBS_DISPLAY_MV_BUDGET_PCT / 100u;
}

/* The longest skip run that keeps the MV near 15 fps at this canvas rate (>= 1; 25 fps: 1 = 12.5 fps). */
static inline uint32_t obs_display_max_consecutive_skips(uint64_t interval_ns)
{
	if (interval_ns == 0)
		return OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS;
	const uint64_t ticks = (OBS_DISPLAY_MV_FLOOR_PERIOD_NS + interval_ns / 2) / interval_ns;
	return ticks >= 2 ? (uint32_t)(ticks - 1) : 1u;
}

/* The peak after a render of dur ns: a new max at once, else a slow decay (1/16 per render,
 * ~0.7 s half-life at 15 fps) that never falls below the render just measured. */
static inline uint64_t obs_display_mv_peak_update(uint64_t peak_ns, uint64_t dur_ns)
{
	if (dur_ns >= peak_ns)
		return dur_ns;
	const uint64_t decayed = peak_ns - peak_ns / 16u;
	return decayed > dur_ns ? decayed : dur_ns;
}

/* The cost the gate tests: the EWMA alone hides the spikes. 0 only while not warmed up. */
static inline uint64_t obs_display_mv_cost_ns(uint64_t ewma_ns, uint64_t peak_ns)
{
	if (ewma_ns == 0)
		return 0;
	return peak_ns > ewma_ns ? peak_ns : ewma_ns;
}

/* obs_display_should_skip() with the floor as a parameter, and the floor checked before the
 * cadence skip: a display already skipped max_skips ticks in a row renders now. */
static inline bool obs_display_should_skip_k(uint32_t render_divisor, uint32_t frame_counter, uint64_t cost_ns,
					     uint64_t elapsed_ns, uint64_t budget_ns, uint32_t consecutive_skips,
					     uint32_t max_skips)
{
	if (render_divisor < 1) /* program output + preview: never throttled */
		return false;
	if (cost_ns == 0) /* not warmed up: render once to measure its cost */
		return false;
	if (consecutive_skips >= max_skips) /* the fps floor: never a few-fps MV */
		return false;
	if (render_divisor > 1 && (frame_counter % render_divisor) != 0)
		return true;
	return elapsed_ns + cost_ns > budget_ns;
}

/* obs#130: every display goes through the gate, so the floors of several displays can fire on
 * the same tick (all skip a heavy tick, all are forced on the next one) and push it late
 * together. At most ONE over-budget (floor-forced) render per tick: a later one waits, up to
 * this many skips in a row (30 fps canvas: 3 = 7.5 fps worst case, 60 fps: 7). */
static inline uint32_t obs_display_hard_max_skips(uint32_t max_skips)
{
	return 2u * max_skips + 1u;
}

/* obs#130: the gate let a display render. Should it wait one more tick? Only a warmed,
 * over-budget render (the floor forced it), and only when this tick's one forced render is
 * already taken or the render would run the tick past its interval. At the hard cap it
 * renders regardless: the fps guarantee beats the token. */
static inline bool obs_display_floor_defer(uint64_t cost_ns, uint64_t elapsed_ns, uint64_t budget_ns,
					   uint64_t interval_ns, uint32_t consecutive_skips, uint32_t max_skips,
					   bool forced_taken)
{
	if (cost_ns == 0 || elapsed_ns + cost_ns <= budget_ns)
		return false;
	if (consecutive_skips >= obs_display_hard_max_skips(max_skips))
		return false;
	return forced_taken || elapsed_ns + cost_ns > interval_ns;
}

/* The fps the floor guarantees: canvas fps / (max_skips + 1). */
static inline double obs_display_guaranteed_fps(double canvas_fps, uint32_t max_skips)
{
	return canvas_fps / (double)(max_skips + 1u);
}

/*
 * obs#132 — the display stage's call split for the graphics stall-probe line. One graphics loop
 * on strih-snv sat 88 ms off CPU inside render_displays() (a blocking X / EGL call) and the line
 * could not say where. render_display() stamps its calls; this keeps the SLOWEST display of the
 * iteration with its own split. Graphics thread only: plain fields, clock reads, no lock.
 */
#define OBS_DISPLAY_PROBE_MV (1ULL << 32) /* id flag: the Multiview, named by its monitor id */

struct obs_display_probe {
	uint64_t id; /* low 32 bits: the display's audit id, | OBS_DISPLAY_PROBE_MV; 0 = none */
	uint64_t make_current_ns; /* gs_load_swapchain (eglMakeCurrent on the window surface) */
	uint64_t resize_ns;       /* gs_resize on a size change */
	uint64_t draw_ns;         /* begin_scene + clear + draw callbacks + end_scene */
	uint64_t swap_ns;         /* gs_present (eglSwapInterval + eglSwapBuffers) */
	uint64_t ctx_ns;          /* the shared gs_enter_context / gs_leave_context (all displays) */
	uint64_t total_ns;        /* the kept display's whole render, for the slowest pick */
};

static inline uint64_t obs_display_probe_span(uint64_t from, uint64_t to)
{
	return to > from ? to - from : 0;
}

/* t_begin..t_loaded = make_current, ..t_resized = resize, ..t_drawn = draw, ..t_end = swap. A
 * display whose present was not ready passes t_drawn = t_end = t_resized. */
static inline void obs_display_probe_note(struct obs_display_probe *p, uint64_t id, uint64_t t_begin,
					  uint64_t t_loaded, uint64_t t_resized, uint64_t t_drawn, uint64_t t_end)
{
	const uint64_t total = obs_display_probe_span(t_begin, t_end);
	if (p->id != 0 && total <= p->total_ns)
		return;
	p->id = id;
	p->total_ns = total;
	p->make_current_ns = obs_display_probe_span(t_begin, t_loaded);
	p->resize_ns = obs_display_probe_span(t_loaded, t_resized);
	p->draw_ns = obs_display_probe_span(t_resized, t_drawn);
	p->swap_ns = obs_display_probe_span(t_drawn, t_end);
}

/*
 * camera-box #879 — canvas-rate EFFECTIVE render divisor for a throttleable surface.
 *
 * The frontend's configured divisor (2, OBSProjector.cpp; or the aux-sender default) is a
 * throttleable MARKER plus an UPPER BOUND. The effective cadence divisor is derived from the
 * canvas frame interval targeting ~30fps cells: round(33.3ms / interval), clamped to
 * [1, configured_divisor]. 60fps canvas -> 2 (unchanged); 30fps canvas -> 1 (the surface renders
 * every tick, so it is PURELY budget-gated -- degrades only under real pressure, never
 * unconditionally). This is the EXACT derivation render_display() computes inline for the
 * projector path (#776); extracted here (additive -- the existing header is untouched) so the
 * aux NDI sender path (ndi_filter, #879) reuses it verbatim instead of duplicating it.
 *
 * frame_interval_ns == 0 (video not running) leaves the configured value untouched, matching
 * render_display() which only derives when interval != 0.
 *
 * Tier-0 authority: src/render_budget.rs::effective_render_divisor (byte-identical results,
 * proven by the C-parity harness in tests/aux_sender_budget_879.rs).
 */
static inline uint32_t obs_effective_render_divisor(uint32_t configured_divisor,
						    uint64_t frame_interval_ns)
{
	if (frame_interval_ns == 0)
		return configured_divisor;
	uint32_t derived = (uint32_t)((33333333ULL + frame_interval_ns / 2) / frame_interval_ns);
	if (derived < 1)
		derived = 1;
	return derived < configured_divisor ? derived : configured_divisor;
}

/*
 * obs#155: the aux pass's decision (obs_aux_render_should_skip in obs.c). The pass runs after the
 * program and before the displays, so elapsed_ns (the time since the tick start) is everything
 * spent before this sender: the program and the senders before it. Budget 90 % of the interval,
 * the sender's canvas-rate effective divisor, and the #293 cap of
 * OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS skips in a row.
 */
static inline bool obs_aux_pass_should_skip(uint32_t render_divisor, uint32_t frame_counter, uint64_t ewma_ns,
					    uint64_t elapsed_ns, uint64_t interval_ns, uint32_t consecutive_skips)
{
	const uint32_t divisor = obs_effective_render_divisor(render_divisor, interval_ns);
	return obs_display_should_skip(divisor, frame_counter, ewma_ns, elapsed_ns, interval_ns - interval_ns / 10,
				       consecutive_skips);
}

/*
 * camera-box #771 — MV fps observability: audit-window period + alarm floor.
 *
 * render_display() (obs-display.c) emits a `multiview-audit:` line every
 * MULTIVIEW_AUDIT_WINDOW_NS carrying a throttleable projector's ACTUAL render cadence
 * (real renders / window), so the multiview fps is VISIBLE in the OBS log (drift-guard /
 * rig-health-audit / E2E preflight facet) and can be alarmed on a collapse — the user's
 * binding "multiview musí byť plynulé a merané" requirement.
 */
#define MULTIVIEW_AUDIT_WINDOW_NS 5000000000ULL	     /* emit the audit line ~every 5s */
#define MULTIVIEW_AUDIT_FLOOR_TOLERANCE_FPS 2.0	     /* fps jitter band below the target floor */

/*
 * The MV-fps alarm floor for a projector's TARGET rate: target_fps − tolerance (#776). A
 * throttleable projector rendering below this over a window has collapsed (freeze / budget
 * starvation) and must alarm. Pure + dependency-free so the C log line, the E2E gate, and
 * drift-guard all apply the SAME threshold. Clamped to >= 0 (a degenerate target_fps never
 * yields a negative floor).
 *
 * #1212: the floor is AREA-INDEPENDENT -- the same target - tol at every render area, including
 * strih's 4K (3840x2160) multiview. The issue-1110 report-only sentinel above 1080p was RETIRED
 * once the full log history showed strih's 4K MV median rendered_fps is 29.8-30.0 in every window
 * (max 30.0) -- floor 28 IS achievable at 4K. The bursty single-sample noise that motivated the
 * sentinel is handled where it belongs, in the gate (src/mv_audit.rs::gate_log judges the median
 * of the recent window, not one sample), not by un-gating a whole area class.
 *
 * target_fps = canvas_fps / effective_divisor -- the ~30fps-cell rate the projector actually
 * renders at (both broadcast boxes: strih 30fps canvas / divisor 1, imag 60fps canvas / divisor 2,
 * both -> target 30 -> floor 28). #776: the floor tracks the TARGET, not canvas/2. The pre-#776
 * canvas/2 model assumed every throttleable projector used divisor 2 (MV = canvas/2); once
 * obs_effective_render_divisor() derives the divisor from the canvas rate, a 30fps-canvas box
 * renders MV at divisor 1 = 30fps, so canvas/2 (= 13) is half the real target and a genuine
 * collapse to ~14-27fps would slip under it unalarmed.
 *
 * Tier-0 authority: src/mv_audit.rs::mv_floor_fps (byte-identical results).
 */
static inline double obs_multiview_floor_fps(double target_fps)
{
	double floor_fps = target_fps - MULTIVIEW_AUDIT_FLOOR_TOLERANCE_FPS;
	return floor_fps < 0.0 ? 0.0 : floor_fps;
}
