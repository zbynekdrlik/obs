/* obs#155: the aux senders' pass, on real libobs and libobs-opengl.
 *
 * A scene's NDI output (ndi_filter) made its frame only when a display drew the scene, so it
 * followed the Multiview's rate. It now renders from libobs's aux pass
 * (obs_add_aux_render_callback). The test runs a 30 fps canvas with NO display and checks:
 *
 *   - the pass runs once a graphics tick (its count against a tick callback's, +-1), inside the
 *     graphics context;
 *   - it runs after the program each tick: when the pass starts, the main rendered callback
 *     (inside output_frames) has run once since this tick's tick callback (tick_sources, which
 *     comes before output_frames);
 *   - a scene the pass draws renders its source each time, with no display drawing it;
 *   - an async input drawn by the pass through a filter (as ndi_filter draws its parent, with
 *     obs_source_skip_video_filter) shows the frame pushed to it: the pixel read back is lit. That
 *     needs obs_source_prepare_async_video first, since no display draws the input;
 *   - the pass's gate on the live tick: a sender costing a whole interval is always skipped, the
 *     #293 cap always renders it after OBS_DISPLAY_MAX_CONSECUTIVE_SKIPS skips, and a 1 us sender
 *     renders on most passes (a slow runner tick may skip it; the pure decision is replayed in
 *     tests/vendored/tests/scene_ndi_output_pass_155.rs);
 *   - a sender with a filter below it (a LUT under the NDI filter) draws through
 *     obs_filter_get_target_ref + obs_filter_render_target: the filter below renders once a pass,
 *     and the filter above the sender never renders (the chain is not re-entered from the top);
 *   - after obs_remove_aux_render_callback the pass never runs again;
 *   - obs_source_restore_filters (undo/redo of a filter paste) tells a filter it drops
 *     (filter_remove) and one it creates (filter_add), so a sender that shows its scene on add and
 *     stops on remove leaves the scene's showing balanced. Inside either callback the filter's own
 *     parent is the source, as on obs_source_filter_add / _remove (ndi_filter disconnects its
 *     scene's rename handler through obs_filter_get_parent).
 *
 *   aux-pass-test <libobs data dir>   (the SDK's share/obs/libobs/, which holds the effects)
 *
 * Exit 0 = every check held. */

#include <obs.h>
#include <graphics/graphics.h>
#include <util/platform.h>
#include <util/threading.h>

#include <stdbool.h>
#include <stdio.h>
#include <string.h>

static int failures;

static void expect(bool ok, const char *what)
{
	fprintf(stderr, "%s: %s\n", ok ? "OK" : "FAIL", what);
	if (!ok)
		failures++;
}

/* A video source that counts its renders. */
static volatile long source_renders;

static const char *counter_name(void *type_data)
{
	(void)type_data;
	return "aux pass counter";
}

static void *counter_create(obs_data_t *settings, obs_source_t *source)
{
	(void)settings;
	(void)source;
	return bzalloc(1);
}

static void counter_destroy(void *data)
{
	bfree(data);
}

static uint32_t counter_size(void *data)
{
	(void)data;
	return 16;
}

static void counter_render(void *data, gs_effect_t *effect)
{
	(void)data;
	(void)effect;
	os_atomic_inc_long(&source_renders);
}

/* The same source, not counted: the chain scene's content. */
static void plain_render(void *data, gs_effect_t *effect)
{
	(void)data;
	(void)effect;
}

/* An async input: frames pushed with obs_source_output_video. */
static const char *async_name(void *type_data)
{
	(void)type_data;
	return "aux pass async";
}

/* A pass-through filter: what ndi_filter's video_render does since obs#155. */
static const char *through_name(void *type_data)
{
	(void)type_data;
	return "aux pass through";
}

static void *through_create(obs_data_t *settings, obs_source_t *source)
{
	(void)settings;
	return source;
}

static void through_destroy(void *data)
{
	(void)data;
}

static void through_render(void *data, gs_effect_t *effect)
{
	(void)effect;
	obs_source_skip_video_filter(data);
}

static volatile long ticks;
/* A filter that counts its renders and passes the picture through, and one that processes it (as a
 * LUT or color correction does: obs_source_process_filter_begin renders its target). */
static volatile long above_renders;
static volatile long lower_renders;

static void above_render(void *data, gs_effect_t *effect)
{
	(void)effect;
	os_atomic_inc_long(&above_renders);
	obs_source_skip_video_filter(data);
}

static void lower_render(void *data, gs_effect_t *effect)
{
	(void)effect;
	os_atomic_inc_long(&lower_renders);
	if (obs_source_process_filter_begin(data, GS_RGBA, OBS_ALLOW_DIRECT_RENDERING))
		obs_source_process_filter_end(data, obs_get_base_effect(OBS_EFFECT_DEFAULT), 0, 0);
}

/* A filter that shows its scene on filter_add and stops on filter_remove, as ndi_filter does. */
static volatile long shows_added;
static volatile long shows_removed;

static volatile long parent_mismatches;

static void showing_add(void *data, obs_source_t *parent)
{
	if (obs_filter_get_parent(data) != parent)
		os_atomic_inc_long(&parent_mismatches);
	os_atomic_inc_long(&shows_added);
	obs_source_inc_showing(parent);
}

static void showing_remove(void *data, obs_source_t *parent)
{
	/* As on obs_source_filter_remove: the parent is the source and the target is still set. */
	if (obs_filter_get_parent(data) != parent || !obs_filter_get_target(data))
		os_atomic_inc_long(&parent_mismatches);
	os_atomic_inc_long(&shows_removed);
	obs_source_dec_showing(parent);
}

static obs_source_t *chain_scene;
static obs_source_t *chain_sender;
static volatile long chain_passes;

static volatile long main_rendered;
static volatile long passes;
static volatile long out_of_order;
static volatile long no_context;
static volatile long gate_errors;
static volatile long cheap_skips;
static volatile long gate_samples;
static volatile long main_rendered_at_tick = -1;
static obs_source_t *scene_source;
static obs_source_t *async_source;
static obs_source_t *through_filter;
static gs_texrender_t *texrender;
static gs_stagesurf_t *stage;
static volatile long lit_passes;

static void on_tick(void *param, float seconds)
{
	(void)param;
	(void)seconds;
	os_atomic_inc_long(&ticks);
	os_atomic_set_long(&main_rendered_at_tick, os_atomic_load_long(&main_rendered));
}

static void on_main_rendered(void *param)
{
	(void)param;
	os_atomic_inc_long(&main_rendered);
}

static void draw(obs_source_t *source)
{
	gs_texrender_reset(texrender);
	if (gs_texrender_begin(texrender, 64, 64)) {
		struct vec4 clear;
		vec4_zero(&clear);
		gs_clear(GS_CLEAR_COLOR, &clear, 0.0f, 0);
		gs_ortho(0.0f, 64.0f, 0.0f, 64.0f, -100.0f, 100.0f);
		obs_source_video_render(source);
		gs_texrender_end(texrender);
	}
}

static void on_aux_pass(void *param)
{
	(void)param;
	os_atomic_inc_long(&passes);
	const long at_tick = os_atomic_load_long(&main_rendered_at_tick);
	if (at_tick >= 0 && os_atomic_load_long(&main_rendered) != at_tick + 1)
		os_atomic_inc_long(&out_of_order);
	if (!gs_get_context())
		os_atomic_inc_long(&no_context);

	if (!texrender)
		texrender = gs_texrender_create(GS_RGBA, GS_ZS_NONE);
	draw(scene_source);

	/* The sender in the middle of a scene's filter chain, drawn as ndi_filter draws it. */
	obs_source_t *target = obs_filter_get_target_ref(chain_scene, chain_sender);
	if (target) {
		gs_texrender_reset(texrender);
		if (gs_texrender_begin(texrender, 64, 64)) {
			struct vec4 clear;
			vec4_zero(&clear);
			gs_clear(GS_CLEAR_COLOR, &clear, 0.0f, 0);
			gs_ortho(0.0f, 64.0f, 0.0f, 64.0f, -100.0f, 100.0f);
			obs_filter_render_target(chain_scene, target);
			gs_texrender_end(texrender);
		}
		obs_source_release(target);
		os_atomic_inc_long(&chain_passes);
	}

	/* The async input below a filter, drawn as ndi_filter draws its parent. */
	obs_source_prepare_async_video(async_source);
	gs_texrender_reset(texrender);
	if (gs_texrender_begin(texrender, 16, 16)) {
		struct vec4 clear;
		vec4_zero(&clear);
		gs_clear(GS_CLEAR_COLOR, &clear, 0.0f, 0);
		gs_ortho(0.0f, 16.0f, 0.0f, 16.0f, -100.0f, 100.0f);
		obs_source_skip_video_filter(through_filter);
		gs_texrender_end(texrender);
		if (!stage)
			stage = gs_stagesurface_create(16, 16, GS_RGBA);
		gs_stage_texture(stage, gs_texrender_get_texture(texrender));
		uint8_t *px;
		uint32_t linesize;
		if (gs_stagesurface_map(stage, &px, &linesize)) {
			if (px[8 * linesize + 8 * 4] || px[8 * linesize + 8 * 4 + 1] || px[8 * linesize + 8 * 4 + 2])
				os_atomic_inc_long(&lit_passes);
			gs_stagesurface_unmap(stage);
		}
	}

	/* The gate, from inside the pass (the tick has a start). A 1 us sender fits; a sender as
	 * long as the interval does not, unless it already skipped 3 ticks in a row (#293). */
	{
		const uint64_t interval = obs_get_frame_interval_ns();
		os_atomic_inc_long(&gate_samples);
		if (obs_aux_render_should_skip(1, 1, 1000, 0))
			os_atomic_inc_long(&cheap_skips);
		if (!obs_aux_render_should_skip(1, 1, interval, 0))
			os_atomic_inc_long(&gate_errors);
		if (obs_aux_render_should_skip(1, 1, interval, 3))
			os_atomic_inc_long(&gate_errors);
	}
}

int main(int argc, char **argv)
{
	if (argc != 2) {
		fprintf(stderr, "usage: %s <libobs data dir>\n", argv[0]);
		return 2;
	}
	if (!obs_startup("en-US", NULL, NULL)) {
		fprintf(stderr, "FAIL: obs_startup\n");
		return 1;
	}
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
	obs_add_data_path(argv[1]);
#pragma GCC diagnostic pop

	struct obs_video_info ovi = {0};
	ovi.graphics_module = "libobs-opengl";
	ovi.fps_num = 30;
	ovi.fps_den = 1;
	ovi.base_width = 64;
	ovi.base_height = 64;
	ovi.output_width = 64;
	ovi.output_height = 64;
	ovi.output_format = VIDEO_FORMAT_NV12;
	ovi.adapter = 0;
	ovi.gpu_conversion = true;
	ovi.colorspace = VIDEO_CS_709;
	ovi.range = VIDEO_RANGE_PARTIAL;
	ovi.scale_type = OBS_SCALE_BICUBIC;
	int reset = obs_reset_video(&ovi);
	expect(reset == OBS_VIDEO_SUCCESS, "obs_reset_video 64x64 NV12 on libobs-opengl");
	if (reset != OBS_VIDEO_SUCCESS) {
		obs_shutdown();
		return 1;
	}

	struct obs_source_info counter = {0};
	counter.id = "aux_pass_counter";
	counter.type = OBS_SOURCE_TYPE_INPUT;
	counter.output_flags = OBS_SOURCE_VIDEO;
	counter.get_name = counter_name;
	counter.create = counter_create;
	counter.destroy = counter_destroy;
	counter.get_width = counter_size;
	counter.get_height = counter_size;
	counter.video_render = counter_render;
	obs_register_source(&counter);
	struct obs_source_info plain = counter;
	plain.id = "aux_pass_plain";
	plain.video_render = plain_render;
	obs_register_source(&plain);

	struct obs_source_info async = {0};
	async.id = "aux_pass_async";
	async.type = OBS_SOURCE_TYPE_INPUT;
	async.output_flags = OBS_SOURCE_ASYNC_VIDEO;
	async.get_name = async_name;
	async.create = counter_create;
	async.destroy = counter_destroy;
	obs_register_source(&async);

	/* A scene no display draws, holding the counter; shown as a sender shows it. */
	obs_scene_t *scene = obs_scene_create_private("aux pass scene");
	scene_source = obs_scene_get_source(scene);
	obs_source_t *src = obs_source_create_private("aux_pass_counter", "counter", NULL);
	obs_scene_add(scene, src);
	obs_source_inc_showing(scene_source);

	struct obs_source_info through = {0};
	through.id = "aux_pass_through";
	through.type = OBS_SOURCE_TYPE_FILTER;
	through.output_flags = OBS_SOURCE_VIDEO;
	through.get_name = through_name;
	through.create = through_create;
	through.destroy = through_destroy;
	through.video_render = through_render;
	obs_register_source(&through);

	struct obs_source_info above = through;
	above.id = "aux_pass_above";
	above.video_render = above_render;
	obs_register_source(&above);
	struct obs_source_info lower = through;
	lower.id = "aux_pass_lower";
	lower.video_render = lower_render;
	obs_register_source(&lower);

	/* A second scene: filters lower (bottom), sender (pass-through), above (top). Nothing but the
	 * pass draws it. obs_source_filter_add puts each new filter on top. */
	obs_scene_t *scene2 = obs_scene_create_private("aux pass chain scene");
	chain_scene = obs_scene_get_source(scene2);
	obs_source_t *src2 = obs_source_create_private("aux_pass_plain", "plain", NULL);
	obs_scene_add(scene2, src2);
	obs_source_t *lower_filter = obs_source_create_private("aux_pass_lower", "lower", NULL);
	chain_sender = obs_source_create_private("aux_pass_through", "sender", NULL);
	obs_source_t *above_filter = obs_source_create_private("aux_pass_above", "above", NULL);
	obs_source_filter_add(chain_scene, lower_filter);
	obs_source_filter_add(chain_scene, chain_sender);
	obs_source_filter_add(chain_scene, above_filter);

	async_source = obs_source_create_private("aux_pass_async", "async", NULL);
	obs_source_set_async_unbuffered(async_source, true);
	obs_source_inc_showing(async_source);
	through_filter = obs_source_create_private("aux_pass_through", "through", NULL);
	obs_source_filter_add(async_source, through_filter);

	obs_add_main_rendered_callback(on_main_rendered, NULL);
	obs_add_tick_callback(on_tick, NULL);
	os_sleep_ms(200);
	const long renders_before = os_atomic_load_long(&source_renders);
	const long ticks_before = os_atomic_load_long(&ticks);
	obs_add_aux_render_callback(on_aux_pass, NULL);

	/* One async frame, pushed while the pass runs. */
	os_sleep_ms(300);
	uint8_t pixels[16 * 16 * 4];
	memset(pixels, 0x80, sizeof(pixels));
	struct obs_source_frame frame = {0};
	frame.data[0] = pixels;
	frame.linesize[0] = 16 * 4;
	frame.width = 16;
	frame.height = 16;
	frame.format = VIDEO_FORMAT_BGRA;
	frame.timestamp = os_gettime_ns();
	obs_source_output_video(async_source, &frame);

	os_sleep_ms(700);
	obs_remove_aux_render_callback(on_aux_pass, NULL);
	const long t = os_atomic_load_long(&ticks) - ticks_before;
	const long p = os_atomic_load_long(&passes);
	const long renders = os_atomic_load_long(&source_renders) - renders_before;
	fprintf(stderr, "ticks: %ld, passes: %ld, scene source renders: %ld, out of order: %ld, cheap skips: %ld/%ld\n",
		t, p, renders, os_atomic_load_long(&out_of_order), os_atomic_load_long(&cheap_skips),
		os_atomic_load_long(&gate_samples));

	expect(p >= 20, "the pass runs with no display (>= 20 passes in about 1 s)");
	expect(p >= t - 1 && p <= t + 1, "the pass runs once a graphics tick (passes = ticks +-1)");
	expect(os_atomic_load_long(&no_context) == 0, "the pass runs inside the graphics context");
	expect(os_atomic_load_long(&out_of_order) == 0,
	       "each tick the program renders after the tick callback and before the pass");
	expect(renders >= p - 1 && renders <= p + 1, "the scene drawn by the pass renders its source each pass");
	fprintf(stderr, "lit passes after the async frame: %ld\n", os_atomic_load_long(&lit_passes));
	expect(os_atomic_load_long(&lit_passes) > 0,
	       "an async input drawn by the pass through its filter shows its pushed frame");
	expect(os_atomic_load_long(&gate_errors) == 0,
	       "the gate: an interval-long sender always skips, and the #293 cap always renders it");
	expect(os_atomic_load_long(&cheap_skips) * 2 < os_atomic_load_long(&gate_samples),
	       "the gate: a 1 us sender renders on most passes");

	const long cp = os_atomic_load_long(&chain_passes);
	fprintf(stderr, "chain passes: %ld, lower renders: %ld, above renders: %ld\n", cp,
		os_atomic_load_long(&lower_renders), os_atomic_load_long(&above_renders));
	expect(cp >= 20 && os_atomic_load_long(&lower_renders) == cp,
	       "a sender with a filter below draws that filter once a pass");
	expect(os_atomic_load_long(&above_renders) == 0,
	       "a sender with a filter below never draws the filters above it");

	os_sleep_ms(300);
	expect(os_atomic_load_long(&passes) == p, "after removal the pass never runs again");

	/* Undo/redo of a filter paste: restore drops B, then brings it back as a new instance. */
	struct obs_source_info shower = through;
	shower.id = "aux_pass_shower";
	shower.filter_add = showing_add;
	shower.filter_remove = showing_remove;
	obs_register_source(&shower);
	obs_scene_t *scene3 = obs_scene_create_private("aux pass restore scene");
	obs_source_t *s3 = obs_scene_get_source(scene3);
	obs_source_t *fa = obs_source_create("aux_pass_shower", "restore A", NULL, NULL);
	obs_source_filter_add(s3, fa);
	obs_data_array_t *only_a = obs_source_backup_filters(s3);
	obs_source_t *fb = obs_source_create("aux_pass_shower", "restore B", NULL, NULL);
	obs_source_filter_add(s3, fb);
	obs_data_array_t *a_and_b = obs_source_backup_filters(s3);
	obs_source_release(fb);
	obs_source_restore_filters(s3, only_a);
	fprintf(stderr, "restore: added %ld, removed %ld (after dropping B)\n", os_atomic_load_long(&shows_added),
		os_atomic_load_long(&shows_removed));
	expect(os_atomic_load_long(&shows_removed) == 1, "restore tells the filter it drops (filter_remove)");
	obs_source_restore_filters(s3, a_and_b);
	expect(os_atomic_load_long(&shows_added) == 3, "restore tells the filter it creates (filter_add)");
	obs_data_array_release(only_a);
	obs_data_array_release(a_and_b);
	obs_source_t *fb2 = obs_source_get_filter_by_name(s3, "restore B");
	obs_source_filter_remove(s3, fb2);
	obs_source_release(fb2);
	obs_source_filter_remove(s3, fa);
	obs_source_release(fa);
	expect(os_atomic_load_long(&shows_added) == os_atomic_load_long(&shows_removed) && !obs_source_showing(s3),
	       "after restore and removal the scene's showing is balanced");
	fprintf(stderr, "filter_add/remove calls whose filter parent was not the source (or target unset): %ld\n",
		os_atomic_load_long(&parent_mismatches));
	expect(os_atomic_load_long(&parent_mismatches) == 0,
	       "in filter_add / filter_remove the filter's parent is the source, restore included");
	obs_scene_release(scene3);

	obs_remove_main_rendered_callback(on_main_rendered, NULL);
	obs_remove_tick_callback(on_tick, NULL);
	obs_enter_graphics();
	gs_texrender_destroy(texrender);
	gs_stagesurface_destroy(stage);
	obs_leave_graphics();
	obs_source_dec_showing(async_source);
	obs_source_dec_showing(scene_source);
	obs_source_filter_remove(async_source, through_filter);
	obs_source_release(through_filter);
	obs_source_release(async_source);
	obs_source_release(src);
	obs_scene_release(scene);
	obs_source_filter_remove(chain_scene, above_filter);
	obs_source_filter_remove(chain_scene, chain_sender);
	obs_source_filter_remove(chain_scene, lower_filter);
	obs_source_release(above_filter);
	obs_source_release(chain_sender);
	obs_source_release(lower_filter);
	obs_source_release(src2);
	obs_scene_release(scene2);
	obs_shutdown();

	if (failures)
		fprintf(stderr, "%d check(s) failed\n", failures);
	else
		fprintf(stderr, "PASS: 0 check(s) failed\n");
	return failures ? 1 : 0;
}
