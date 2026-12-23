//! #1153 (sticky-unlock recovery) — the dead-pairing watchdog + full in-dock pairing-state reset.
//!
//! Live evidence (2026-08-26): after the E2E's ±1 s video-latency restore step the dock's
//! marker↔QR pairing died (ring_hit frozen at chance level, crc_ok rate ~1/256 chance floor) and
//! STAYED dead for 2+ hours until a manual OBS restart, while a fresh instance locked within
//! ~2.5 min under identical ambient conditions. Every pre-existing unlock/reset path is
//! decoded-marker-driven, and the #1177 staleness detector is display-only — nothing ever reset
//! the pairing state, so an OBS restart was the only cure. The fix: a pure, parity-mirrored
//! epoch watchdog observed at the #690 diag tick, whose fire resets ALL in-dock pairing state
//! (ring, cluster, offset history, audit tracker, decoder rolling window) and logs one
//! PAIRING-RECOVER evidence line; plus non-finite-sample hardening in the shared decode kernel (a
//! NaN prefix-sum poison is the one upstream latch class the dock can neutralize itself). The mono
//! mixdown it also hardened was removed by issue 1367: every channel now has its own decoder.
//!
//! This file covers ONLY the OBS-glue half (`sync-test-output*.cpp`, which pulls in libobs/quirc
//! and is compiled only by the strih bundle job) plus source-presence of the mirrored seams —
//! the pure watchdog/kernel logic itself is covered by the `av_sync_dock`/`qpsk_marker` unit
//! tests and the committed C++ self-test (`av_sync_dock_cpp_mirror_gate`). Source-presence
//! guard, same convention as `av_sync_dock_audio_diag_stats.rs`.

#[path = "support/obs_src.rs"]
mod obs_src;

#[allow(dead_code)]
#[path = "support/av_sync_dock_output.rs"]
mod av_sync_dock_output;
#[path = "support/vstack.rs"]
mod vstack;

const DOCK_OUTPUT: &str = av_sync_dock_output::LABEL;
const DOCK_AUDIO_HPP: &str = "vendor/av-sync-dock/src/camera-box-audio.hpp";
// issue 1381 moved the decode kernel and the streaming decoder into their own files.
const DOCK_SCAN_HPP: &str = "vendor/av-sync-dock/src/camera-box-marker-scan.hpp";
const RUST_DOCK: &str = "src/av_sync_dock.rs";
const RUST_KERNEL: &str = "av/marker/src/qpsk_marker_scan.rs";

fn repo_file(rel: &str) -> String {
    let p = obs_src::path(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn squish(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn pairing_watchdog_is_wired_into_the_diag_tick_and_resets_all_pairing_state() {
    let src = squish(&av_sync_dock_output::source());
    for marker in [
        // the watchdog instance + its observe at the diag tick
        "camerabox::CbDockPairingWatchdog cb_pairing_watchdog;",
        "st->cb_pairing_watchdog.observe(",
        // the reset scope: ring + cluster + history + audit + decoder window
        "st->cb_offset_cluster = camerabox::RollingOffsetCluster::dock();",
        "st->cb_offset_history.clear();",
        "st->cb_lock_audit = camerabox::CbLockAuditTracker();",
        "st->cb_audio_dec->reset_window();",
        // the one-shot evidence line (mutually non-substring marker token)
        "av-sync-dock: PAIRING-RECOVER",
    ] {
        assert!(
            src.contains(marker),
            "{DOCK_OUTPUT}: #1153 marker `{marker}` is gone — the dead-pairing recovery \
             (watchdog observe at the diag tick + full in-dock pairing-state reset) regressed. \
             Without it a sticky post-latency-step unlock is only curable by an OBS restart. \
             Re-apply."
        );
    }
}

/// #1153 guarded the old mono mixdown (skip a non-finite sample per channel, so one poisoned
/// channel could never wipe a marker riding another). Issue 1367 removed the mixdown: every channel
/// now has its own decoder (`camera-box-channel-pick.hpp`), so a poisoned channel cannot touch
/// another at all, and the kernel reads a non-finite sample as silence
/// (`cpp_mirror_carries_the_watchdog_and_the_kernel_sanitize` below).
#[test]
fn a_poisoned_channel_cannot_touch_another_channel() {
    let pick = squish(&repo_file(
        "vendor/av-sync-dock/src/camera-box-channel-pick.hpp",
    ));
    assert!(
        pick.contains("fresh.push_back(decoders[i].push(planes[i], frames));"),
        "camera-box-channel-pick.hpp: each channel must feed its OWN decoder (issue 1367) — a \
         shared sum would let a poisoned channel wipe a marker riding another (#1153)"
    );
    let src = squish(&av_sync_dock_output::source());
    assert!(
        !src.contains("acc += s;"),
        "{DOCK_OUTPUT}: a channel sum is back in the audio path (issue 1367)"
    );
}

#[test]
fn cpp_mirror_carries_the_watchdog_and_the_kernel_sanitize() {
    let src = squish(&(repo_file(DOCK_AUDIO_HPP) + &repo_file(DOCK_SCAN_HPP)));
    for marker in [
        "constexpr uint64_t CB_DOCK_PAIRING_DEAD_NS",
        "constexpr uint64_t CB_DOCK_PAIRING_MIN_RING_HITS",
        "class CbDockPairingWatchdog",
        "void reset_window()",
        "if (!std::isfinite(x)) x = 0.0;",
    ] {
        assert!(
            src.contains(marker),
            "{DOCK_AUDIO_HPP} + {DOCK_SCAN_HPP}: #1153 marker `{marker}` is gone — the C++ mirror of the \
             dead-pairing watchdog / decoder window reset / kernel non-finite sanitize regressed. \
             Re-apply in lockstep with vstack:vcapture/src/av_sync_dock.rs + vstack:av/marker/src/qpsk_marker.rs."
        );
    }
}

#[test]
fn rust_reference_carries_the_watchdog_and_the_kernel_sanitize() {
    let dock = squish(&vstack::cambox(RUST_DOCK));
    for marker in [
        "pub const DOCK_PAIRING_DEAD_NS",
        "pub const DOCK_PAIRING_MIN_RING_HITS",
        "pub struct DockPairingWatchdog",
        "pub fn reset_window(&mut self)",
    ] {
        assert!(
            dock.contains(marker),
            "{RUST_DOCK}: #1153 marker `{marker}` is gone — the Rust reference of the \
             dead-pairing watchdog / decoder window reset regressed. Re-apply."
        );
    }
    let kernel = squish(&vstack::read(RUST_KERNEL));
    assert!(
        kernel.contains("let x = if x.is_finite() { x } else { 0.0 };"),
        "{RUST_KERNEL}: #1153 non-finite input sanitize is gone from the decode kernel's \
         prefix-sum loop — one NaN sample would again poison the whole window. Re-apply."
    );
}
