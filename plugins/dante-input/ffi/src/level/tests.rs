use super::*;

/// obs#177: the level of `planes` pushed as one window, tenths of a dBFS.
fn level_of(planes: &[&[f32]]) -> Option<(i32, i32)> {
    let level = Level::default();
    level.note(planes, planes[0].len());
    level.read(true).map(|l| (l.peak_tenths, l.rms_tenths))
}

/// obs#177 (camera-box#1642): the program's peak and RMS over the status line's window. 0.5 is -6.0 dBFS; a square
/// wave's RMS is its peak, a full-scale sine's 3.0 dB under it.
#[test]
fn the_mix_level_is_the_window_s_peak_and_rms_over_both_channels() {
    let square: Vec<f32> = (0..1024)
        .map(|f| if f % 2 == 0 { 0.5 } else { -0.5 })
        .collect();
    assert_eq!(level_of(&[&square, &square]), Some((-60, -60)));
    assert_eq!(level_of(&[&square]), Some((-60, -60)), "a mono mix");
    let sine: Vec<f32> = (0..1024)
        .map(|f| (std::f32::consts::TAU * f as f32 / 64.0).sin())
        .collect();
    assert_eq!(level_of(&[&sine, &sine]), Some((0, -30)));
    // One channel dead: the peak holds, the RMS over both is 3 dB lower. Either side counts.
    let dead = vec![0.0f32; 1024];
    assert_eq!(level_of(&[&square, &dead]), Some((-60, -90)));
    assert_eq!(level_of(&[&dead, &square]), Some((-60, -90)));
}

/// obs#177: digital silence is the floor, not `none`; a window without a push is `none`.
#[test]
fn silence_reads_the_floor_and_no_push_reads_none() {
    let dead = vec![0.0f32; 1024];
    let floor = crate::status::SILENCE_TENTHS;
    assert_eq!(level_of(&[&dead, &dead]), Some((floor, floor)));
    let tiny = vec![1.0e-20f32; 1024];
    assert_eq!(level_of(&[&tiny, &tiny]), Some((floor, floor)));
    // A broken sample never hides the level of the others.
    let mut broken = vec![0.5f32; 1024];
    broken[3] = f32::NAN;
    broken[4] = f32::INFINITY;
    assert_eq!(level_of(&[&broken, &broken]), Some((-60, -60)));
    let level = Level::default();
    assert_eq!(level.read(true), None);
}

/// obs#177: a take starts the next window, a peek leaves it: the program going silent shows in the
/// first whole window after it, not under an old peak.
#[test]
fn a_take_starts_the_next_level_window_and_a_peek_leaves_it() {
    let level = Level::default();
    let loud = vec![0.5f32; 1024];
    let dead = vec![0.0f32; 1024];
    level.note(&[&loud, &loud], 1024);
    level.note(&[&dead, &dead], 1024);
    let both = level.read(false).expect("a level");
    assert_eq!((both.peak_tenths, both.rms_tenths), (-60, -90));
    assert_eq!(level.read(true), Some(both), "a peek leaves the window");
    assert_eq!(level.read(true), None, "a take starts the next window");
    level.note(&[&dead, &dead], 1024);
    let floor = crate::status::SILENCE_TENTHS;
    assert_eq!(
        level.read(true).map(|l| (l.peak_tenths, l.rms_tenths)),
        Some((floor, floor))
    );
}
