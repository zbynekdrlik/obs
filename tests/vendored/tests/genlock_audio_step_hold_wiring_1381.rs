//! Issue 1381 (design 5882391108) — the WIRING of the per-source audio SKEW HOLD across a wall step,
//! the timecode ASRC's placement re-seed and the beyond-cap backstop.
//!
//! The decisions are pinned elsewhere: `vstack:rig/core/src/genlock_audio_pairing.rs` `audio_step_hold` (its C port by
//! `vstack:vcapture/tests/genlock_audio_step_hold_parity_1381.rs`), the compensator's re-seed and backstop by
//! `vstack:vcapture/tests/asrc_compensator_parity_1367.rs`, the behaviour by the two-clock bench
//! `vstack:vcapture/src/asrc_timecode_step_bench.rs`. This file pins that `obs-source.c` CALLS them where the design
//! says: the ingest maps the term, the previous term and the timecode ASRC's stamp through the HELD
//! offset, a release that moves the placement by more than one packet places, the backstop places a
//! jump the owed cap cannot hold, the ASRC is not fed while a hold runs, and the render thread leaves
//! the shallow latch and both video-delay tracker calls alone meanwhile. (The Windows workflows
//! that mirrored this list in pwsh were retired in camera-box by its issue 1505; the Windows boxes run the pinned obs
//! release.)
//!
//! Std-only on purpose: it runs under `cargo test` AND standalone
//! (`CARGO_MANIFEST_DIR=<repo>/tests/vendored rustc --test --edition 2021 tests/genlock_audio_step_hold_wiring_1381.rs`).
//! Every anchor is whitespace-squished.

use std::fs;
use std::path::PathBuf;

const OBS_SOURCE: &str = "vendor/obs-studio/libobs/obs-source.c";
const OBS_INTERNAL: &str = "vendor/obs-studio/libobs/obs-internal.h";
const ASRC_C: &str = "vendor/obs-studio/libobs/media-io/asrc-compensator.c";
const ASRC_H: &str = "vendor/obs-studio/libobs/media-io/asrc-compensator.h";

/// The `obs-source.c` wiring (squished).
const STEP_HOLD_WIRING: [&str; 17] = [
    "#include \"obs-genlock-wall-step.h\"",
    "int64_t genlock_off_ns = genlock_off_live_ns; const int genlock_step_release = genlock_audio_step_hold_source( source, genlock_hold_mode == GENLOCK_AUDIO_HOLD_TIMECODE, genlock_off_live_ns, data->timestamp, genlock_step_packet_ns, os_time, genlock_timeline_reset, &genlock_off_ns);",
    "&source->genlock_audio_step_step_ns, &source->genlock_audio_step_prev_arrival_ns, &source->genlock_audio_step_relabel_pending, &source->genlock_audio_step_unmatched_ns, &source->genlock_audio_step_unmatched_at_ns, timecode, off_live_ns, raw_ts_ns, packet_ns, now_ns, timeline_reset, GENLOCK_WALL_STEP_MIN_NS, off_out);",
    "genlock_audio_place_term_ns(genlock_hold_mode, genlock_hold_ms, genlock_off_ns, genlock_timing_adjust);",
    "genlock_audio_place_term_ns( prev_genlock_audio_hold_mode, prev_genlock_audio_delay_ms, genlock_off_ns, genlock_timing_adjust);",
    "if (genlock_audio_step_places(source, genlock_step_release, genlock_off_live_ns, genlock_step_packet_ns, genlock_asrc_tc, push_back, sample_rate, in.timestamp, genlock_intended_ns)) { push_back = false; in.timestamp = genlock_intended_ns; }",
    "if (genlock_audio_step_release_places( release, genlock_audio_step_residual_ns(source->genlock_audio_step_held_off_ns, off_live_ns), packet_ns)) return true; if (!asrc_tc || source->genlock_audio_step_active || !push_back || !source->audio_ts) return false;",
    "return asrc_compensator_place_beyond_cap( &source->asrc, genlock_audio_asrc_error_ms(genlock_audio_place_error_ns(append_ns, intended_ns), source->genlock_audio_slew_remaining_ns), source->asrc_tc_raw_s * 1000.0);",
    "if (genlock_asrc_tc && genlock_asrc_measured && !source->genlock_audio_step_active) asrc_timecode_ingest(source, genlock_audio_stamp_mono_ns(data->timestamp, genlock_off_ns), genlock_asrc_err_ms, genlock_asrc_appended); else if (source->genlock_audio_step_active) source->asrc_tc_have_prev = false;",
    "genlock_audio_step_log(source, genlock_step_release, genlock_relabel, genlock_relabel_off_jump_ns, genlock_relabel_move_ns, genlock_off_live_ns, os_time);",
    "step_ms=%+.3f held_ms=%.1f released=%s residual_ms=%+.1f",
    "if (genlock_audio_step_video_frozen(source)) { if (relock) source->genlock_audio_step_relock_pending = true; return; }",
    "if (n2_on_grid && !genlock_audio_step_video_frozen(source)) genlock_video_delay_track(",
    "const uint64_t genlock_delay_tick_wall = genlock_n1_tick_wall_now(wall_now); if (genlock_n1_tick_is_on_grid(genlock_delay_tick_wall, interval) && !genlock_audio_step_video_frozen(source)) genlock_video_delay_track(&source->genlock_video_delay_smoothed_ns,",
    "if (source->genlock_audio_step_relock_pending) relock = true; source->genlock_audio_step_relock_pending = false;",
    "static bool genlock_audio_step_video_frozen(const obs_source_t *source) { return source->genlock_audio_step_active && genlock_audio_step_freezes_video(true, source->genlock_audio_step_start_ns, os_gettime_ns()); }",
    "source->context.name ? source->context.name : \"?\", (double)step_ns / 1e6, (double)held_ns / 1e6,",
];

/// Shapes that must be GONE: the live offset feeding the timecode ASRC's stamp or the placement term
/// directly (the step would reach both before the sender follows).
const STEP_HOLD_ABSENT: [&str; 2] = [
    "genlock_audio_stamp_mono_ns(data->timestamp, genlock_off_live_ns)",
    "genlock_audio_place_term_ns(genlock_hold_mode, genlock_hold_ms, genlock_off_live_ns,",
];

/// Issue 1381 (design 5900385541) — the RELABEL wiring (squished): a packet whose stamps jumped WITH
/// the wall step continues the source's timeline before the smoothing and in the system-domain check,
/// so it APPENDS (no 70 ms re-placement, no > 2 s reset), and the step-hold line counts it.
const RELABEL_WIRING: [&str; 6] = [
    "const bool genlock_relabel = source->timing_set && source->next_audio_ts_min != 0 && genlock_audio_relabel_source(source, genlock_hold_mode == GENLOCK_AUDIO_HOLD_TIMECODE, genlock_off_live_ns, data->timestamp, genlock_step_packet_ns, &genlock_relabel_off_jump_ns, &genlock_relabel_move_ns);",
    "if (genlock_relabel) { source->next_audio_ts_min = data->timestamp; source->genlock_audio_relabels++; }",
    "if ((genlock_relabel || genlock_relabel_pending || genlock_arrival_rebase_sys) && source->next_audio_sys_ts_min) source->next_audio_sys_ts_min = in.timestamp; if (source->next_audio_sys_ts_min == in.timestamp) { push_back = true;",
    "if (!genlock_audio_step_relabel_jumps(source->genlock_audio_step_active, source->genlock_audio_step_prev_off_ns, source->genlock_audio_step_prev_raw_ns, source->genlock_audio_step_prev_packet_ns, source->genlock_audio_step_held_off_ns, timecode, off_live_ns, raw_ts_ns, &stamp_jump_ns, &off_jump_ns) || !genlock_audio_relabel(stamp_jump_ns, off_jump_ns, packet_ns, GENLOCK_WALL_STEP_MIN_NS)) return false;",
    "const uint64_t genlock_step_packet_ns = conv_frames_to_time(sample_rate, in.frames);",
    "\"holds=%u relabels=%u pending=%d (issue 1381)\"",
];

/// Issue 1381 (design 5901213031) — the PENDING relabel and the relabel remainder booking (squished):
/// a stamp-only jump with continuous arrival (the sender's box stepped first) continues the source's
/// timeline before the smoothing (the system-domain continuation is `RELABEL_WIRING[2]`), the skew
/// hold carries the pending state, a relabel's remainder is added to the placement slew before the
/// backstop, and the step-hold line counts a resolved pending relabel.
const PENDING_WIRING: [&str; 5] = [
    "const bool genlock_relabel_pending = source->timing_set && source->next_audio_ts_min != 0 && genlock_audio_relabel_pending_source(source, genlock_hold_mode == GENLOCK_AUDIO_HOLD_TIMECODE, genlock_off_live_ns, data->timestamp, genlock_step_packet_ns, os_time);",
    "if (genlock_relabel_pending) source->next_audio_ts_min = data->timestamp;",
    "source->genlock_audio_slew_remaining_ns += genlock_audio_relabel_book_ns( genlock_relabel ? genlock_relabel_move_ns : genlock_audio_step_residual_ns(source->genlock_audio_step_held_off_ns, genlock_off_live_ns), genlock_relabel || genlock_step_release == GENLOCK_AUDIO_STEP_RELABEL_PENDING, push_back && source->audio_ts, genlock_asrc_tc);",
    "return genlock_audio_step_relabel_pending_starts( source->genlock_audio_step_active, source->genlock_audio_step_prev_off_ns, source->genlock_audio_step_prev_raw_ns, source->genlock_audio_step_prev_packet_ns, source->genlock_audio_step_prev_arrival_ns, source->genlock_audio_step_nominal_age_ns, source->genlock_audio_step_unmatched_ns, source->genlock_audio_step_unmatched_at_ns, timecode, off_live_ns, raw_ts_ns, packet_ns, now_ns, GENLOCK_WALL_STEP_MIN_NS);",
    "if (release == GENLOCK_AUDIO_STEP_RELABEL_PENDING) source->genlock_audio_relabels++;",
];

/// The step-hold log marker and every other `genlock-*` OBS-log family a parser keys on.
const MARKER: &str = "genlock-audio-step-hold";
const OTHER_FAMILIES: [&str; 12] = [
    "genlock-fifo audit",
    "genlock-relock",
    "genlock-shallow-lock",
    "genlock-shallow-remeasure",
    "genlock-regrid",
    "genlock-reap",
    "genlock-ndi-output",
    "genlock-ndi-filter",
    "genlock-min-latency",
    "genlock-wall-step",
    "genlock-lock",
    "genlock-lock-json",
];

fn read(rel: &str) -> String {
    let path = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn squish(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `source_output_audio_data`'s body (squished), up to the next function.
fn audio_ingest(src: &str) -> &str {
    let at = src
        .find("static void source_output_audio_data(")
        .expect("issue 1381: source_output_audio_data is gone");
    let body = &src[at..];
    &body[..body.find("enum convert_type {").unwrap_or(body.len())]
}

fn at(hay: &str, needle: &str) -> usize {
    hay.find(needle)
        .unwrap_or_else(|| panic!("issue 1381: `{needle}` not found"))
}

#[test]
fn the_ingest_holds_the_pre_step_offset_1381() {
    let src = squish(&read(OBS_SOURCE));
    for needle in STEP_HOLD_WIRING {
        assert_eq!(
            src.matches(needle).count(),
            1,
            "issue 1381: obs-source.c must carry `{needle}` exactly once -- the audio skew hold across \
             a wall step is no longer wired as designed"
        );
    }
    for needle in STEP_HOLD_ABSENT {
        assert!(
            !src.contains(needle),
            "issue 1381: obs-source.c maps `{needle}` through the LIVE wall offset again -- a wall \
             step would reach the placement / the timecode ASRC before the sender follows"
        );
    }
    let ingest = audio_ingest(&src);
    // the hold is decided on the live offset, before any term is computed from the held one
    let live = at(ingest, "const int64_t genlock_off_live_ns =");
    let hold = at(ingest, STEP_HOLD_WIRING[1]);
    let term = at(ingest, STEP_HOLD_WIRING[3]);
    let prev = at(ingest, STEP_HOLD_WIRING[4]);
    assert!(live < hold && hold < term && term < prev);
    // the release placement / backstop decide push_back after the sync-offset branch and BEFORE the
    // slew fold, which reads the placement
    let sync = at(ingest, "if (source->last_sync_offset != sync_offset) {");
    let places = at(ingest, STEP_HOLD_WIRING[5]);
    let fold = at(
        ingest,
        "const int64_t genlock_fold_ns = genlock_audio_placed_slew_fold_ns(",
    );
    assert!(
        sync < places && places < fold,
        "issue 1381: the release placement and the backstop must decide the placement after the \
         sync-offset branch and before the slew fold (which reads the placement)"
    );
    // the ASRC feed and the log run after the buffer lock is released
    let unlock = at(
        ingest,
        "pthread_mutex_unlock(&source->audio_buf_mutex); /* camera-box issue 1367",
    );
    let feed = at(ingest, STEP_HOLD_WIRING[8]);
    let log = at(ingest, STEP_HOLD_WIRING[9]);
    let signal = at(ingest, "source_signal_audio_data(source, data,");
    assert!(unlock < feed && feed < log && log < signal);
    // the helpers sit before the ingest; the log helper counts each released hold
    let ingest_at = at(&src, "static void source_output_audio_data(");
    for helper in [
        "static int genlock_audio_step_hold_source(",
        "static bool genlock_audio_step_places(",
        "static void genlock_audio_step_log(",
    ] {
        assert!(
            at(&src, helper) < ingest_at,
            "issue 1381: `{helper}` must precede the ingest"
        );
    }
    assert!(
        src.contains(
            "if (!released && !relabel) return; if (released) source->genlock_audio_step_holds++;"
        ),
        "issue 1381: one log line per released hold (counted) and per relabel"
    );
}

#[test]
fn a_relabel_appends_through_the_smoothing_and_the_system_check_1381() {
    // design 5900385541: a packet whose stamps jumped WITH the wall step continues the source's
    // timeline -- the raw-domain smoothing sees no jump (no 70 ms re-placement, no handle_ts_jump
    // past 2 s) and the system-domain check appends (never the second MAX_TS_VAR reset)
    let src = squish(&read(OBS_SOURCE));
    for needle in RELABEL_WIRING {
        assert_eq!(
            src.matches(needle).count(),
            1,
            "issue 1381: obs-source.c must carry `{needle}` exactly once -- a relabelled packet would \
             be placed r early (r ms overwritten) or reset the whole buffer past 2 s again"
        );
    }
    let ingest = audio_ingest(&src);
    // the relabel is decided on the live offset and the skew hold's state BEFORE the hold takes the
    // packet, and rebases the raw-domain timeline before the smoothing reads it
    let live = at(ingest, "const int64_t genlock_off_live_ns =");
    let packet = at(ingest, RELABEL_WIRING[4]);
    let decide = at(ingest, RELABEL_WIRING[0]);
    let rebase = at(ingest, RELABEL_WIRING[1]);
    let direct = at(
        ingest,
        "if (uint64_diff(in.timestamp, os_time) < MAX_TS_VAR) {",
    );
    let smooth = at(
        ingest,
        "diff = uint64_diff(source->next_audio_ts_min, in.timestamp);",
    );
    let jump = at(
        ingest,
        "handle_ts_jump(source, source->next_audio_ts_min, in.timestamp, diff, os_time);",
    );
    let lock = at(ingest, "pthread_mutex_lock(&source->audio_buf_mutex);");
    let sys = at(ingest, RELABEL_WIRING[2]);
    let second = at(
        ingest,
        "reset_audio_timing(source, data->timestamp, os_time);",
    );
    let hold = at(ingest, STEP_HOLD_WIRING[1]);
    assert!(
        live < packet
            && packet < decide
            && decide < rebase
            && rebase < direct
            && direct < smooth
            && smooth < jump
            && jump < lock
            && lock < sys
            && sys < second
            && second < hold,
        "issue 1381: the relabel must be decided before the smoothing, rebase the raw timeline \
         before it and the system timeline inside the buffer lock before its check, and read the \
         skew hold's state before the hold takes the packet"
    );
    // the live offset is read ONCE per packet (the relabel and the placement share it)
    assert_eq!(
        ingest.matches("genlock_audio_wall_to_mono_ns(").count(),
        1,
        "issue 1381: the ingest reads the live wall->mono offset once per packet"
    );
    assert!(
        squish(&read(OBS_INTERNAL)).contains("uint32_t genlock_audio_relabels;"),
        "issue 1381: obs-internal.h lost the relabel counter"
    );
}

#[test]
fn a_pending_relabel_continues_the_timeline_and_a_relabel_books_on_the_slew_1381() {
    // design 5901213031: the pending start is decided with the relabel -- on the live offset and the
    // skew hold's state, before the smoothing -- and continues the raw timeline there; the relabel
    // remainder is added to the placement slew after the hold and the sync-offset branch, BEFORE the
    // step placement / backstop and the ASRC error input read the owed slew
    let src = squish(&read(OBS_SOURCE));
    for needle in PENDING_WIRING {
        assert_eq!(
            src.matches(needle).count(),
            1,
            "issue 1381: obs-source.c must carry `{needle}` exactly once -- a sender that stepped \
             first would be spliced / reset again, or a relabel remainder left to the level loop"
        );
    }
    let ingest = audio_ingest(&src);
    let live = at(ingest, "const int64_t genlock_off_live_ns =");
    let relabel = at(ingest, RELABEL_WIRING[0]);
    let decide = at(ingest, PENDING_WIRING[0]);
    let rebase = at(ingest, PENDING_WIRING[1]);
    let direct = at(
        ingest,
        "if (uint64_diff(in.timestamp, os_time) < MAX_TS_VAR) {",
    );
    let sys = at(ingest, RELABEL_WIRING[2]);
    let hold = at(ingest, STEP_HOLD_WIRING[1]);
    let tc = at(ingest, "const bool genlock_asrc_tc =");
    let sync = at(ingest, "if (source->last_sync_offset != sync_offset) {");
    let book = at(ingest, PENDING_WIRING[2]);
    let places = at(ingest, STEP_HOLD_WIRING[5]);
    let err = at(
        ingest,
        "genlock_asrc_err_ms = genlock_audio_asrc_error_ms(genlock_place_err_ns, source->genlock_audio_slew_remaining_ns);",
    );
    assert!(
        live < relabel
            && relabel < decide
            && decide < rebase
            && rebase < direct
            && direct < sys
            && sys < hold
            && hold < tc
            && tc < sync
            && sync < book
            && book < places
            && places < err,
        "issue 1381: the pending relabel must be decided with the relabel before the smoothing, and \
         the relabel remainder booked after the hold and the sync-offset branch, before the \
         placement decision and the ASRC error input"
    );
    // the wrapper sits before the ingest, the pending state in the source
    assert!(
        at(&src, "static bool genlock_audio_relabel_pending_source(")
            < at(&src, "static void source_output_audio_data("),
        "issue 1381: the pending wrapper must precede the ingest"
    );
    let h = squish(&read(OBS_INTERNAL));
    for field in [
        "bool genlock_audio_step_relabel_pending;",
        "uint64_t genlock_audio_step_prev_arrival_ns;",
    ] {
        assert!(
            h.contains(field),
            "issue 1381: obs-internal.h lost the pending-relabel field `{field}`"
        );
    }
    // the log line counts a resolved pending relabel after its hold count
    assert!(
        src.contains("if (released) source->genlock_audio_step_holds++; if (release == GENLOCK_AUDIO_STEP_RELABEL_PENDING) source->genlock_audio_relabels++;"),
        "issue 1381: a resolved pending relabel is a released hold AND a relabel"
    );
}

#[test]
fn the_render_thread_freezes_the_latch_and_both_trackers_1381() {
    let src = squish(&read(OBS_SOURCE));
    let latch = at(&src, "static void genlock_shallow_latch(");
    let body = &src[latch..];
    let body = &body[..body.find(" static ").unwrap_or(body.len())];
    let seen = at(
        body,
        "source->genlock_shallow_relocks_seen = source->genlock_relocks;",
    );
    let frozen = at(body, STEP_HOLD_WIRING[11]);
    let sticky = at(body, "genlock_n1_shallow_sticky_track(");
    assert!(
        seen < frozen && frozen < sticky,
        "issue 1381: the shallow latch must return while the audio holds across a wall step -- after \
         the backlog relock count is taken (a relock in the hold is absorbed), before the sticky \
         floor and the latch sample the step as frame age"
    );
    assert_eq!(
        src.matches("genlock_video_delay_track(").count(),
        3,
        "issue 1381: the definition and the two present tails only"
    );
    assert_eq!(
        src.matches("!genlock_audio_step_video_frozen(source)) genlock_video_delay_track(")
            .count(),
        2,
        "issue 1381: BOTH present-tail video-delay tracker calls (N==1 conveyor, N>=2 grid release) \
         must be frozen while the audio holds across a wall step"
    );
}

#[test]
fn the_source_carries_the_hold_state_1381() {
    let h = squish(&read(OBS_INTERNAL));
    for field in [
        "bool genlock_audio_step_active;",
        "int64_t genlock_audio_step_prev_off_ns;",
        "uint64_t genlock_audio_step_prev_raw_ns;",
        "uint64_t genlock_audio_step_prev_packet_ns;",
        "int64_t genlock_audio_step_nominal_age_ns;",
        "uint64_t genlock_audio_step_nominal_dev_since_ns;",
        "uint32_t genlock_audio_step_nominal_warm;",
        "int64_t genlock_audio_step_held_off_ns;",
        "uint64_t genlock_audio_step_start_ns;",
        "int64_t genlock_audio_step_step_ns;",
        "uint32_t genlock_audio_step_holds;",
        // ROZHODNUTÉ 5903945145: the step the stamps never matched, and when it was remembered
        "int64_t genlock_audio_step_unmatched_ns;",
        "uint64_t genlock_audio_step_unmatched_at_ns;",
    ] {
        assert!(
            h.contains(field),
            "issue 1381: obs-internal.h lost the skew-hold field `{field}`"
        );
    }
}

#[test]
fn the_compensator_reseeds_at_a_placement_and_backstops_the_cap_1381() {
    let c = squish(&read(ASRC_C));
    for needle in [
        "c->level_err_ema_ms = place_err_ms - c->level_target_ms;",
        "bool asrc_compensator_place_beyond_cap(struct asrc_compensator *c, double place_err_ms, double packet_ms) { if (!c->timecode || !c->level_captured) return false;",
    ] {
        assert!(
            c.contains(needle),
            "issue 1381: asrc-compensator.c lost `{needle}` -- a placement would leave the step's \
             smoothed error (and the restore arm) behind, or a jump beyond the owed cap would be \
             partly booked again"
        );
    }
    let h = squish(&read(ASRC_H));
    assert!(
        h.contains("EXPORT bool asrc_compensator_place_beyond_cap(struct asrc_compensator *c, double place_err_ms, double packet_ms);"),
        "issue 1381: the backstop query is no longer exported"
    );
}

#[test]
fn the_log_marker_is_its_own_family_1381() {
    let src = read(OBS_SOURCE);
    assert_eq!(
        src.matches(MARKER).count(),
        1,
        "issue 1381: `{MARKER}` must be printed by exactly one log call"
    );
    for other in OTHER_FAMILIES {
        assert!(
            !MARKER.contains(other) && !other.contains(MARKER),
            "issue 1381: `{MARKER}` and `{other}` must be mutually non-substring (a parser keyed on \
             one would read the other)"
        );
    }
}

#[test]
fn the_render_thread_freeze_is_bounded_and_replays_a_relock_1381() {
    // review round 1: the render thread's view of the hold is bounded by the same 10 s on its own
    // clock (a source whose audio stops inside a hold never freezes its video side for longer), and
    // a latch relock that lands inside the hold is replayed on the first tick after it, never lost.
    let src = squish(&read(OBS_SOURCE));
    assert!(
        src.contains("static bool genlock_audio_step_video_frozen(const obs_source_t *source) { return source->genlock_audio_step_active && genlock_audio_step_freezes_video(true, source->genlock_audio_step_start_ns, os_gettime_ns()); }"),
        "issue 1381: the render thread must read the hold through the bounded helper"
    );
    assert_eq!(
        src.matches("genlock_audio_step_video_frozen(source)")
            .count(),
        3,
        "issue 1381: the shallow latch and both video-delay tracker calls read the bounded helper"
    );
    assert!(
        !src.contains("if (source->genlock_audio_step_active) return;")
            && !src.contains("!source->genlock_audio_step_active) genlock_video_delay_track("),
        "issue 1381: an unbounded render-thread read of the hold flag is back"
    );
    let latch = at(&src, "static void genlock_shallow_latch(");
    let body = &src[latch..];
    let body = &body[..body.find(" static ").unwrap_or(body.len())];
    for needle in [
        "if (genlock_audio_step_video_frozen(source)) { if (relock) source->genlock_audio_step_relock_pending = true; return; }",
        "if (source->genlock_audio_step_relock_pending) relock = true; source->genlock_audio_step_relock_pending = false;",
    ] {
        assert!(
            body.contains(needle),
            "issue 1381: the shallow latch lost `{needle}` -- a relock inside the hold is dropped"
        );
    }
    assert!(
        squish(&read(OBS_INTERNAL)).contains("bool genlock_audio_step_relock_pending;"),
        "issue 1381: obs-internal.h lost the pending relock"
    );
}

#[test]
fn the_step_hold_log_line_is_null_safe_1381() {
    // review round 1: obs_source_get_name() can return NULL into %s
    let src = squish(&read(OBS_SOURCE));
    let log = at(&src, "static void genlock_audio_step_log(");
    let body = &src[log..];
    let body = &body[..body.find(" static ").unwrap_or(body.len())];
    assert!(
        body.contains("source->context.name ? source->context.name : \"?\"")
            && !body.contains("obs_source_get_name(source)"),
        "issue 1381: the step-hold log line must not pass a NULL name to %s"
    );
}

#[test]
fn a_step_placement_lands_on_the_raw_stamp_and_the_render_check_is_cheap_1381() {
    // review round 2: a step placement lands at the packet's raw-stamp landing (genlock_intended_ns);
    // at the smoothed timestamp a sub-70 ms step whose stamp jump OBS snapped landed the step early.
    // And the render thread reads the clock only while a hold runs (up to three calls per source per
    // tick otherwise).
    let src = squish(&read(OBS_SOURCE));
    assert!(
        src.contains("genlock_asrc_tc, push_back, sample_rate, in.timestamp, genlock_intended_ns)) { push_back = false; in.timestamp = genlock_intended_ns; }"),
        "issue 1381: a step placement must land at genlock_intended_ns"
    );
    assert!(
        src.contains("static bool genlock_audio_step_video_frozen(const obs_source_t *source) { return source->genlock_audio_step_active && genlock_audio_step_freezes_video(true, source->genlock_audio_step_start_ns, os_gettime_ns()); }"),
        "issue 1381: the render-thread helper must test the flag before it reads the clock"
    );
}
