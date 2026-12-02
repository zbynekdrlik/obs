#include "Multiview.hpp"
#include "multiview-split.h"

#include <utility/display-helpers.hpp>
#include <widgets/OBSBasic.hpp>

#include <obs-frontend-api.h>
#include <util/platform.h> // camera-box #1260: os_gettime_ns for per-cell MV render timing

Multiview::Multiview()
{
	InitSafeAreas(&actionSafeMargin, &graphicsSafeMargin, &fourByThreeSafeMargin, &leftLine, &topLine, &rightLine);
}

Multiview::~Multiview()
{
	for (OBSWeakSource &weakSrc : multiviewScenes) {
		OBSSource src = OBSGetStrongRef(weakSrc);
		if (src) {
			obs_source_dec_showing(src);
		}
	}

	obs_enter_graphics();
	gs_vertexbuffer_destroy(actionSafeMargin);
	gs_vertexbuffer_destroy(graphicsSafeMargin);
	gs_vertexbuffer_destroy(fourByThreeSafeMargin);
	gs_vertexbuffer_destroy(leftLine);
	gs_vertexbuffer_destroy(topLine);
	gs_vertexbuffer_destroy(rightLine);
	gs_texrender_destroy(splitTex); // obs#126
	obs_leave_graphics();
}

static OBSSource CreateLabel(const char *name, size_t h)
{
	OBSDataAutoRelease settings = obs_data_create();
	OBSDataAutoRelease font = obs_data_create();

	std::string text;
	text += " ";
	text += name;
	text += " ";

#if defined(_WIN32)
	obs_data_set_string(font, "face", "Arial");
#elif defined(__APPLE__)
	obs_data_set_string(font, "face", "Helvetica");
#else
	obs_data_set_string(font, "face", "Monospace");
#endif
	obs_data_set_int(font, "flags", 1); // Bold text
	obs_data_set_int(font, "size", int(h / 9.81));

	obs_data_set_obj(settings, "font", font);
	obs_data_set_string(settings, "text", text.c_str());
	obs_data_set_bool(settings, "outline", false);
	obs_data_set_int(settings, "opacity", 50);

#ifdef _WIN32
	const char *text_source_id = "text_gdiplus";
#else
	const char *text_source_id = "text_ft2_source";
#endif

	OBSSourceAutoRelease txtSource = obs_source_create_private(text_source_id, name, settings);

	return txtSource.Get();
}

void Multiview::Update(MultiviewLayout multiviewLayout, bool drawLabel, bool drawSafeArea)
{
	this->multiviewLayout = multiviewLayout;
	this->drawLabel = drawLabel;
	this->drawSafeArea = drawSafeArea;
	split.needs_full = true; // obs#126: a new layout or scene list repaints the whole split texture

	struct obs_video_info ovi;
	obs_get_video_info(&ovi);

	uint32_t w = ovi.base_width;
	uint32_t h = ovi.base_height;
	fw = float(w);
	fh = float(h);
	ratio = fw / fh;

	struct obs_frontend_source_list scenes = {};
	obs_frontend_get_scenes(&scenes);

	switch (multiviewLayout) {
	case MultiviewLayout::HORIZONTAL_TOP_18_SCENES:
		pvwprgCX = fw / 2;
		pvwprgCY = fh / 2;

		maxSrcs = 18;
		break;
	case MultiviewLayout::HORIZONTAL_TOP_24_SCENES:
		pvwprgCX = fw / 3;
		pvwprgCY = fh / 3;

		maxSrcs = 24;
		break;
	case MultiviewLayout::SCENES_ONLY_4_SCENES:
		pvwprgCX = fw / 2;
		pvwprgCY = fh / 2;
		maxSrcs = 4;
		break;
	case MultiviewLayout::SCENES_ONLY_9_SCENES:
		pvwprgCX = fw / 3;
		pvwprgCY = fh / 3;
		maxSrcs = 9;
		break;
	case MultiviewLayout::SCENES_ONLY_16_SCENES:
		pvwprgCX = fw / 4;
		pvwprgCY = fh / 4;
		maxSrcs = 16;
		break;
	case MultiviewLayout::SCENES_ONLY_25_SCENES:
		pvwprgCX = fw / 5;
		pvwprgCY = fh / 5;
		maxSrcs = 25;
		break;
	default:
		pvwprgCX = fw / 2;
		pvwprgCY = fh / 2;

		maxSrcs = 8;
	}

	ppiCX = pvwprgCX - thicknessx2;
	ppiCY = pvwprgCY - thicknessx2;
	ppiScaleX = (pvwprgCX - thicknessx2) / fw;
	ppiScaleY = (pvwprgCY - thicknessx2) / fh;

	switch (multiviewLayout) {
	case MultiviewLayout::HORIZONTAL_TOP_18_SCENES:
		scenesCX = pvwprgCX / 3;
		scenesCY = pvwprgCY / 3;
		break;
	case MultiviewLayout::SCENES_ONLY_4_SCENES:
	case MultiviewLayout::SCENES_ONLY_9_SCENES:
	case MultiviewLayout::SCENES_ONLY_16_SCENES:
	case MultiviewLayout::SCENES_ONLY_25_SCENES:
		scenesCX = pvwprgCX;
		scenesCY = pvwprgCY;
		break;
	default:
		scenesCX = pvwprgCX / 2;
		scenesCY = pvwprgCY / 2;
	}

	siCX = scenesCX - thicknessx2;
	siCY = scenesCY - thicknessx2;
	siScaleX = (scenesCX - thicknessx2) / fw;
	siScaleY = (scenesCY - thicknessx2) / fh;

	std::vector<OBSWeakSource> updatedScenes;
	std::vector<OBSSource> updatedLabels;

	updatedLabels.emplace_back(CreateLabel(Str("StudioMode.Preview"), h / 2));
	updatedLabels.emplace_back(CreateLabel(Str("StudioMode.Program"), h / 2));

	size_t i = 0;
	while (i < scenes.sources.num && updatedScenes.size() < maxSrcs) {
		obs_source_t *src = scenes.sources.array[i++];
		OBSDataAutoRelease data = obs_source_get_private_settings(src);

		obs_data_set_default_bool(data, "show_in_multiview", true);
		if (!obs_data_get_bool(data, "show_in_multiview")) {
			continue;
		}

		updatedScenes.emplace_back(OBSGetWeakRef(src));
		obs_source_inc_showing(src);

		updatedLabels.emplace_back(CreateLabel(obs_source_get_name(src), h / 3));
	}

	obs_frontend_source_list_free(&scenes);

	for (OBSWeakSource &weakSrc : multiviewScenes) {
		OBSSource src = OBSGetStrongRef(weakSrc);
		if (src) {
			obs_source_dec_showing(src);
		}
	}

	multiviewScenes = std::move(updatedScenes);
	multiviewLabels = std::move(updatedLabels);
}

static inline uint32_t labelOffset(MultiviewLayout multiviewLayout, obs_source_t *label, uint32_t cx)
{
	uint32_t w = obs_source_get_width(label);

	int n; // Twice of scale factor of preview and program scenes
	switch (multiviewLayout) {
	case MultiviewLayout::HORIZONTAL_TOP_24_SCENES:
		n = 6;
		break;
	case MultiviewLayout::SCENES_ONLY_25_SCENES:
		n = 10;
		break;
	case MultiviewLayout::SCENES_ONLY_16_SCENES:
		n = 8;
		break;
	case MultiviewLayout::SCENES_ONLY_9_SCENES:
		n = 6;
		break;
	case MultiviewLayout::SCENES_ONLY_4_SCENES:
		n = 4;
		break;
	default:
		n = 4;
		break;
	}

	w = uint32_t(w * ((1.0f) / n));
	return (cx / 2) - w;
}

void Multiview::Render(uint32_t cx, uint32_t cy)
{
	OBSBasic *main = (OBSBasic *)obs_frontend_get_main_window();

	// camera-box #1260 lever (1): reset this render's per-item timing accumulators; the render
	// sites below fill them (via recordDraw/timeDraw) and ReportCellStats() publishes them after
	// Render().
	sceneCellCount = 0;
	cellSumNs = 0;
	top1Ns = 0;
	top2Ns = 0;
	top1Name[0] = '\0';
	top2Name[0] = '\0';

	// Bounded copy of a raw source name into a fixed 64-char audit buffer (libobs sanitizes it for
	// the log line; here we only bound it, allocation-free). A NULL name becomes "unnamed" so a
	// real fat cell with no name is never confused with the "-" no-draws placeholder.
	auto mvCopyName = [](char *dst, const char *src) {
		if (!src)
			src = "unnamed";
		size_t i = 0;
		for (; src[i] && i < 63; i++)
			dst[i] = src[i];
		dst[i] = '\0';
	};
	// Fold ONE timed draw's ns into the accumulators + the two-fattest race. Called for EVERY draw
	// whose cost belongs in mv_cell_ms (scene cells, the preview + program big cells, and labels),
	// so mv_ewma_ms - mv_cell_ms is the honest untimed tail.
	auto recordDraw = [&](const char *name, uint64_t dt) {
		cellSumNs += dt;
		if (dt >= top1Ns) {
			top2Ns = top1Ns;
			mvCopyName(top2Name, top1Name);
			top1Ns = dt;
			mvCopyName(top1Name, name);
		} else if (dt > top2Ns) {
			top2Ns = dt;
			mvCopyName(top2Name, name);
		}
	};
	// Time a render call and fold it (os_gettime_ns pair around fn only — the region/matrix setup
	// stays in the untimed tail, consistent across every site).
	auto timeDraw = [&](const char *name, auto &&fn) {
		const uint64_t t0 = os_gettime_ns();
		fn();
		const uint64_t t1 = os_gettime_ns();
		recordDraw(name, (t1 > t0) ? (t1 - t0) : 0);
	};

	uint32_t targetCX, targetCY;
	int x, y;
	float scale;

	targetCX = (uint32_t)fw;
	targetCY = (uint32_t)fh;

	GetScaleAndCenterPos(targetCX, targetCY, cx, cy, x, y, scale);

	OBSSource previewSrc = main->GetCurrentSceneSource();
	OBSSource programSrc = main->GetProgramSource();
	bool studioMode = main->IsPreviewProgramMode();

	auto drawBox = [&](float cx, float cy, uint32_t colorVal) {
		gs_effect_t *solid = obs_get_base_effect(OBS_EFFECT_SOLID);
		gs_eparam_t *color = gs_effect_get_param_by_name(solid, "color");

		gs_effect_set_color(color, colorVal);
		while (gs_effect_loop(solid, "Solid")) {
			gs_draw_sprite(nullptr, 0, (uint32_t)cx, (uint32_t)cy);
		}
	};

	auto setRegion = [&](float bx, float by, float cx, float cy) {
		float vX = int(x + bx * scale);
		float vY = int(y + by * scale);
		float vCX = int(cx * scale);
		float vCY = int(cy * scale);

		float oL = bx;
		float oT = by;
		float oR = (bx + cx);
		float oB = (by + cy);

		startRegion(vX, vY, vCX, vCY, oL, oR, oT, oB);
	};

	auto calcBaseSource = [&](size_t i) {
		switch (multiviewLayout) {
		case MultiviewLayout::HORIZONTAL_TOP_18_SCENES:
			sourceX = (i % 6) * scenesCX;
			sourceY = pvwprgCY + (i / 6) * scenesCY;
			break;
		case MultiviewLayout::HORIZONTAL_TOP_24_SCENES:
			sourceX = (i % 6) * scenesCX;
			sourceY = pvwprgCY + (i / 6) * scenesCY;
			break;
		case MultiviewLayout::VERTICAL_LEFT_8_SCENES:
			sourceX = pvwprgCX;
			sourceY = (i / 2) * scenesCY;
			if (i % 2 != 0) {
				sourceX += scenesCX;
			}
			break;
		case MultiviewLayout::VERTICAL_RIGHT_8_SCENES:
			sourceX = 0;
			sourceY = (i / 2) * scenesCY;
			if (i % 2 != 0) {
				sourceX = scenesCX;
			}
			break;
		case MultiviewLayout::HORIZONTAL_BOTTOM_8_SCENES:
			if (i < 4) {
				sourceX = (float(i) * scenesCX);
				sourceY = 0;
			} else {
				sourceX = (float(i - 4) * scenesCX);
				sourceY = scenesCY;
			}
			break;
		case MultiviewLayout::SCENES_ONLY_4_SCENES:
			sourceX = (i % 2) * scenesCX;
			sourceY = (i / 2) * scenesCY;
			break;
		case MultiviewLayout::SCENES_ONLY_9_SCENES:
			sourceX = (i % 3) * scenesCX;
			sourceY = (i / 3) * scenesCY;
			break;
		case MultiviewLayout::SCENES_ONLY_16_SCENES:
			sourceX = (i % 4) * scenesCX;
			sourceY = (i / 4) * scenesCY;
			break;
		case MultiviewLayout::SCENES_ONLY_25_SCENES:
			sourceX = (i % 5) * scenesCX;
			sourceY = (i / 5) * scenesCY;
			break;
		default: // MultiviewLayout::HORIZONTAL_TOP_8_SCENES:
			if (i < 4) {
				sourceX = (float(i) * scenesCX);
				sourceY = pvwprgCY;
			} else {
				sourceX = (float(i - 4) * scenesCX);
				sourceY = pvwprgCY + scenesCY;
			}
		}
		siX = sourceX + thickness;
		siY = sourceY + thickness;
	};

	auto calcPreviewProgram = [&](bool program) {
		switch (multiviewLayout) {
		case MultiviewLayout::HORIZONTAL_TOP_24_SCENES:
			sourceX = thickness + pvwprgCX / 2;
			sourceY = thickness;
			labelX = offset + pvwprgCX / 2;
			labelY = pvwprgCY;
			if (program) {
				sourceX += pvwprgCX;
				labelX += pvwprgCX;
			}
			break;
		case MultiviewLayout::VERTICAL_LEFT_8_SCENES:
			sourceX = thickness;
			sourceY = pvwprgCY + thickness;
			labelX = offset;
			labelY = pvwprgCY * 2;
			if (program) {
				sourceY = thickness;
				labelY = pvwprgCY;
			}
			break;
		case MultiviewLayout::VERTICAL_RIGHT_8_SCENES:
			sourceX = pvwprgCX + thickness;
			sourceY = pvwprgCY + thickness;
			labelX = pvwprgCX + offset;
			labelY = pvwprgCY * 2;
			if (program) {
				sourceY = thickness;
				labelY = pvwprgCY;
			}
			break;
		case MultiviewLayout::HORIZONTAL_BOTTOM_8_SCENES:
			sourceX = thickness;
			sourceY = pvwprgCY + thickness;
			labelX = offset;
			labelY = pvwprgCY * 2;
			if (program) {
				sourceX += pvwprgCX;
				labelX += pvwprgCX;
			}
			break;
		case MultiviewLayout::SCENES_ONLY_4_SCENES:
		case MultiviewLayout::SCENES_ONLY_9_SCENES:
		case MultiviewLayout::SCENES_ONLY_16_SCENES:
			sourceX = thickness;
			sourceY = thickness;
			labelX = offset;
			break;
		default: // MultiviewLayout::HORIZONTAL_TOP_8_SCENES and 18_SCENES
			sourceX = thickness;
			sourceY = thickness;
			labelX = offset;
			labelY = pvwprgCY;
			if (program) {
				sourceX += pvwprgCX;
				labelX += pvwprgCX;
			}
		}
	};

	auto paintAreaWithColor = [&](float tx, float ty, float cx, float cy, uint32_t color) {
		gs_matrix_push();
		gs_matrix_translate3f(tx, ty, 0.0f);
		drawBox(cx, cy, color);
		gs_matrix_pop();
	};

	// obs#126 (camera-box#1569): when the full-MV cost is high, draw only the due half of the
	// cells into one persistent texture (no clear) and blit the whole texture below. A full
	// redraw runs when the texture is new or resized, after Update(), and when the texture cannot
	// be bound (then the cells go straight to the display, as in one part).
	// review: the 8-bit sRGB texture stands in only for an sRGB swapchain. D3D11 picks SRGB_16F /
	// scRGB on a 10-bit or HDR screen; there the cells keep drawing direct.
	const bool splitAllowed = splitWanted && gs_get_color_space() == GS_CS_SRGB;
	if ((splitWanted && !splitAllowed) != splitRefused) {
		splitRefused = splitWanted && !splitAllowed;
		if (splitRefused)
			blog(LOG_INFO, "multiview: split cells refused, color space %d is not sRGB",
			     (int)gs_get_color_space());
	}
	bool useTex = false;
	bool fullRedraw = false;
	uint64_t everyRenderNs = 0; // the program big cell + its label, drawn on every render
	if (split.parts >= 2) {
		bool texMatches = false;
		if (splitAllowed) {
			if (!splitTex)
				splitTex = gs_texrender_create(GS_RGBA, GS_ZS_NONE);
			gs_texture_t *tex = splitTex ? gs_texrender_get_texture(splitTex) : nullptr;
			texMatches = tex && gs_texture_get_width(tex) == cx && gs_texture_get_height(tex) == cy;
			if (splitTex) {
				gs_texrender_reset(splitTex);
				useTex = gs_texrender_begin(splitTex, cx, cy);
			}
		}
		fullRedraw = mv_split_full(&split, useTex, texMatches);
	}
	if (fullRedraw) {
		if (useTex) {
			// the projector's display background is opaque black (OBSProjector.cpp)
			struct vec4 clearColor;
			vec4_zero(&clearColor);
			clearColor.w = 1.0f;
			gs_clear(GS_CLEAR_COLOR, &clearColor, 0.0f, 0);
		}
	}

	// obs#126: after the cells, blit the split texture and pick the next render's part count.
	auto finishSplit = [&]() {
		// obs#126: blit the whole split texture to the display. Framebuffer sRGB off and blending off
		// make it a plain copy of what the cells drew into the texture.
		if (useTex) {
			gs_texrender_end(splitTex);
			const bool previousSrgb = gs_framebuffer_srgb_enabled();
			gs_enable_framebuffer_srgb(false);
			gs_blend_state_push();
			gs_enable_blending(false);
			gs_effect_t *effect = obs_get_base_effect(OBS_EFFECT_DEFAULT);
			gs_effect_set_texture(gs_effect_get_param_by_name(effect, "image"),
					      gs_texrender_get_texture(splitTex));
			while (gs_effect_loop(effect, "Draw"))
				gs_draw_sprite(gs_texrender_get_texture(splitTex), 0, cx, cy);
			gs_blend_state_pop();
			gs_enable_framebuffer_srgb(previousSrgb);
		}

		// The cost, the phase and the next part count (multiview-split.h, tested as is).
		if (mv_split_finish(&split, cellSumNs, everyRenderNs, useTex, fullRedraw, splitAllowed)) {
			blog(LOG_INFO, "multiview: split cells over %u render(s) (full cost %.2f ms)", split.parts,
			     (double)split.cost_ewma_ns / 1000000.0);
		}
	};

	// Define the whole usable region for the multiview
	startRegion(x, y, targetCX * scale, targetCY * scale, 0.0f, fw, 0.0f, fh);

	// Change the background color to highlight all sources (a split pass keeps the old one: every
	// cell repaints its own opaque frame and background before its picture and label)
	if (!useTex || fullRedraw)
		drawBox(fw, fh, outerColor);

	/* ----------------------------- */
	/* draw sources                  */

	for (size_t i = 0; i < maxSrcs; i++) {
		// obs#126: a split pass draws only its half of the slots
		if (!mv_split_scene_due(i, split.phase, split.parts, fullRedraw))
			continue;

		// Handle all the offsets
		calcBaseSource(i);

		if (i >= multiviewScenes.size()) {
			// Just paint the background and continue
			paintAreaWithColor(sourceX, sourceY, scenesCX, scenesCY, outerColor);
			paintAreaWithColor(siX, siY, siCX, siCY, backgroundColor);
			continue;
		}

		OBSSource src = OBSGetStrongRef(multiviewScenes[i]);

		// We have a source. Now chose the proper highlight color
		uint32_t colorVal = outerColor;
		if (src == programSrc) {
			colorVal = programColor;
		} else if (src == previewSrc) {
			colorVal = studioMode ? previewColor : programColor;
		}

		// Paint the background
		paintAreaWithColor(sourceX, sourceY, scenesCX, scenesCY, colorVal);
		paintAreaWithColor(siX, siY, siCX, siCY, backgroundColor);

		/* ----------- */

		// Render the source
		gs_matrix_push();
		gs_matrix_translate3f(siX, siY, 0.0f);
		gs_matrix_scale3f(siScaleX, siScaleY, 1.0f);
		setRegion(siX, siY, siCX, siCY);
		// camera-box #1260 lever (1): time this scene cell's CPU render (async-texture upload +
		// convert + draw submission) so the MV phase can be attributed per cell. Report-only. Only
		// a live source counts/times as a cell; an expired weak ref (src == NULL) still issues the
		// original no-op render but is not counted, so mv_cells stays the real rendered-cell count.
		if (src) {
			sceneCellCount++;
			timeDraw(obs_source_get_name(src), [&] { obs_source_video_render(src); });
		} else {
			obs_source_video_render(src);
		}
		endRegion();
		gs_matrix_pop();

		/* ----------- */

		// Render the label
		if (!drawLabel) {
			continue;
		}

		obs_source *label = multiviewLabels[i + 2];
		if (!label) {
			continue;
		}

		offset = labelOffset(multiviewLayout, label, scenesCX);

		gs_matrix_push();
		gs_matrix_translate3f(sourceX + offset,
				      sourceY + scenesCY - (obs_source_get_height(label) * ppiScaleY) - (thickness * 3),
				      0.0f);
		gs_matrix_scale3f(ppiScaleX, ppiScaleY, 1.0f);
		drawBox(obs_source_get_width(label), obs_source_get_height(label) + thicknessx2, labelColor);
		gs_matrix_translate3f(0, thickness, 0.0f);
		// #1260: labels land in mv_ewma too — fold them into mv_cell_ms (grouped as "labels")
		// so the untimed-tail residual stays honest.
		timeDraw("labels", [&] { obs_source_video_render(label); });
		gs_matrix_pop();
	}

	if (multiviewLayout == MultiviewLayout::SCENES_ONLY_4_SCENES ||
	    multiviewLayout == MultiviewLayout::SCENES_ONLY_9_SCENES ||
	    multiviewLayout == MultiviewLayout::SCENES_ONLY_16_SCENES ||
	    multiviewLayout == MultiviewLayout::SCENES_ONLY_25_SCENES) {
		endRegion();
		finishSplit();
		return;
	}

	/* ----------------------------- */
	/* draw preview                  */

	// obs#126: the preview big cell (a full scene re-render) goes with the odd slots
	if (mv_split_preview_due(split.phase, split.parts, fullRedraw)) {
		obs_source_t *previewLabel = multiviewLabels[0];
		offset = labelOffset(multiviewLayout, previewLabel, pvwprgCX);
		calcPreviewProgram(false);

		// Paint the background
		paintAreaWithColor(sourceX, sourceY, ppiCX, ppiCY, backgroundColor);

		// Scale and Draw the preview
		gs_matrix_push();
		gs_matrix_translate3f(sourceX, sourceY, 0.0f);
		gs_matrix_scale3f(ppiScaleX, ppiScaleY, 1.0f);
		setRegion(sourceX, sourceY, ppiCX, ppiCY);
		// #1260: the preview big cell is a full scene re-render (Studio Mode is always ON on strih) —
		// a prime fat-item candidate; time it as "preview" so a fat preview can't hide in the untimed
		// tail and mis-route the CPU-vs-GPU read.
		timeDraw("preview", [&] {
			if (studioMode) {
				obs_source_video_render(previewSrc);
			} else {
				obs_render_main_texture();
			}
		});

		if (drawSafeArea) {
			RenderSafeAreas(actionSafeMargin, targetCX, targetCY);
			RenderSafeAreas(graphicsSafeMargin, targetCX, targetCY);
			RenderSafeAreas(fourByThreeSafeMargin, targetCX, targetCY);
			RenderSafeAreas(leftLine, targetCX, targetCY);
			RenderSafeAreas(topLine, targetCX, targetCY);
			RenderSafeAreas(rightLine, targetCX, targetCY);
		}

		endRegion();
		gs_matrix_pop();

		/* ----------- */

		// Draw the Label
		if (drawLabel) {
			gs_matrix_push();
			gs_matrix_translate3f(
				labelX, labelY - (obs_source_get_height(previewLabel) * ppiScaleY) - (thickness * 3), 0.0f);
			gs_matrix_scale3f(ppiScaleX, ppiScaleY, 1.0f);
			drawBox(obs_source_get_width(previewLabel), obs_source_get_height(previewLabel) + thicknessx2,
				labelColor);
			gs_matrix_translate3f(0, thickness, 0.0f);
			timeDraw("labels", [&] { obs_source_video_render(previewLabel); });
			gs_matrix_pop();
		}
	}

	/* ----------------------------- */
	/* draw program                  */

	obs_source_t *programLabel = multiviewLabels[1];
	offset = labelOffset(multiviewLayout, programLabel, pvwprgCX);
	calcPreviewProgram(true);

	paintAreaWithColor(sourceX, sourceY, ppiCX, ppiCY, backgroundColor);
	const uint64_t beforeProgramNs = cellSumNs; // obs#126: the every-render share starts here

	// Scale and Draw the program
	gs_matrix_push();
	gs_matrix_translate3f(sourceX, sourceY, 0.0f);
	gs_matrix_scale3f(ppiScaleX, ppiScaleY, 1.0f);
	setRegion(sourceX, sourceY, ppiCX, ppiCY);
	// #1260: the program big cell renders the main texture — time it as "program".
	timeDraw("program", [&] { obs_render_main_texture(); });
	endRegion();
	gs_matrix_pop();

	/* ----------- */

	// Draw the Label
	if (drawLabel) {
		gs_matrix_push();
		gs_matrix_translate3f(
			labelX, labelY - (obs_source_get_height(programLabel) * ppiScaleY) - (thickness * 3), 0.0f);
		gs_matrix_scale3f(ppiScaleX, ppiScaleY, 1.0f);
		drawBox(obs_source_get_width(programLabel), obs_source_get_height(programLabel) + thicknessx2,
			labelColor);
		gs_matrix_translate3f(0, thickness, 0.0f);
		timeDraw("labels", [&] { obs_source_video_render(programLabel); });
		gs_matrix_pop();
	}
	everyRenderNs += cellSumNs - beforeProgramNs;

	// Region for future usage with additional info.
	if (multiviewLayout == MultiviewLayout::HORIZONTAL_TOP_24_SCENES) {
		// Just paint the background for now
		paintAreaWithColor(thickness, thickness, siCX, siCY * 2 + thicknessx2, backgroundColor);
		paintAreaWithColor(thickness + 2.5 * (thicknessx2 + ppiCX), thickness, siCX, siCY * 2 + thicknessx2,
				   backgroundColor);
	}

	endRegion();
	finishSplit();
}

void Multiview::ReportCellStats(obs_display_t *display)
{
	// camera-box #1260 lever (1): hand the last Render()'s per-cell aggregate to libobs, which
	// folds it into this projector's #771 audit window and prints mv_cells/mv_cell_ms/... on the
	// multiview-audit line. libobs sanitizes the names (space/'='/':' -> '_') so the whitespace-
	// tokenized line stays parseable; it is a no-op for a non-throttleable display. Report-only.
	obs_display_report_multiview_cells(display, sceneCellCount, cellSumNs, top1Ns, top1Name, top2Ns, top2Name);
}

OBSSource Multiview::GetSourceByPosition(int x, int y)
{
	int pos = -1;
	QWidget *rec = QApplication::activeWindow();
	if (!rec) {
		return nullptr;
	}
	int cx = rec->width();
	int cy = rec->height();
	int minX = 0;
	int minY = 0;
	int maxX = cx;
	int maxY = cy;

	switch (multiviewLayout) {
	case MultiviewLayout::HORIZONTAL_TOP_18_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
		}
		minY = cy / 2;

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 6);
		pos += ((y - minY) / ((maxY - minY) / 3)) * 6;

		break;
	case MultiviewLayout::HORIZONTAL_TOP_24_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
			minY = cy / 3;
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
			minY = (cy / 2) - (validY / 6);
		}

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 6);
		pos += ((y - minY) / ((maxY - minY) / 4)) * 6;

		break;
	case MultiviewLayout::VERTICAL_LEFT_8_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			minY = (cy / 2) - (validY / 2);
			maxY = (cy / 2) + (validY / 2);
		}

		minX = cx / 2;

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = 2 * ((y - minY) / ((maxY - minY) / 4));
		if (x > minX + ((maxX - minX) / 2)) {
			pos++;
		}
		break;
	case MultiviewLayout::VERTICAL_RIGHT_8_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
		} else {
			int validY = cx / ratio;
			minY = (cy / 2) - (validY / 2);
			maxY = (cy / 2) + (validY / 2);
		}

		maxX = (cx / 2);

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = 2 * ((y - minY) / ((maxY - minY) / 4));
		if (x > minX + ((maxX - minX) / 2)) {
			pos++;
		}
		break;
	case MultiviewLayout::HORIZONTAL_BOTTOM_8_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			minY = (cy / 2) - (validY / 2);
		}

		maxY = (cy / 2);

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 4);
		if (y > minY + ((maxY - minY) / 2)) {
			pos += 4;
		}
		break;
	case MultiviewLayout::SCENES_ONLY_4_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
			minY = (cy / 2) - (validY / 2);
		}

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 2);
		pos += ((y - minY) / ((maxY - minY) / 2)) * 2;

		break;
	case MultiviewLayout::SCENES_ONLY_9_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
			minY = (cy / 2) - (validY / 2);
		}

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 3);
		pos += ((y - minY) / ((maxY - minY) / 3)) * 3;

		break;
	case MultiviewLayout::SCENES_ONLY_16_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
			minY = (cy / 2) - (validY / 2);
		}

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 4);
		pos += ((y - minY) / ((maxY - minY) / 4)) * 4;

		break;
	case MultiviewLayout::SCENES_ONLY_25_SCENES:
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
			minY = (cy / 2) - (validY / 2);
		}

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 5);
		pos += ((y - minY) / ((maxY - minY) / 5)) * 5;

		break;
	default: // MultiviewLayout::HORIZONTAL_TOP_8_SCENES
		if (float(cx) / float(cy) > ratio) {
			int validX = cy * ratio;
			minX = (cx / 2) - (validX / 2);
			maxX = (cx / 2) + (validX / 2);
		} else {
			int validY = cx / ratio;
			maxY = (cy / 2) + (validY / 2);
		}

		minY = (cy / 2);

		if (x < minX || x > maxX || y < minY || y > maxY) {
			break;
		}

		pos = (x - minX) / ((maxX - minX) / 4);
		if (y > minY + ((maxY - minY) / 2)) {
			pos += 4;
		}
	}

	if (pos < 0 || pos >= (int)multiviewScenes.size()) {
		return nullptr;
	}

	return OBSGetStrongRef(multiviewScenes[pos]);
}
