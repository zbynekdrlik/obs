//! obs#177: the level of OBS's program mix, as OBS hands it to the plugin: what the status line's
//! `mix_peak_dbfs` and `mix_rms_dbfs` say. It needs no Dante clock and no TX.

use std::sync::{Mutex, PoisonError};

use crate::status::{MixLevel, SILENCE_TENTHS};
use crate::tx::stereo;

/// The level of one window at a time. Its three figures move together under one lock, so a window
/// never counts samples without their sound (a false silence).
/// OBS's audio thread only tries the lock: a chunk that meets the status thread's read (a few ns,
/// once a line) is left out of the level, never waited for.
#[derive(Debug, Default)]
pub struct Level(Mutex<Window>);

#[derive(Debug, Default, Clone, Copy)]
struct Window {
    /// The largest |sample|.
    peak: f32,
    /// The sum of the samples' squares.
    sum: f64,
    /// Both channels' samples.
    samples: u64,
}

impl Level {
    /// One chunk of OBS's planes. A sample that is not finite counts as silence.
    pub fn note(&self, planes: &[&[f32]], frames: usize) {
        let Some((left, right)) = stereo(planes, frames) else {
            return;
        };
        let mut peak = 0.0f32;
        let mut sum = 0.0f64;
        for &x in left.iter().chain(right) {
            let a = if x.is_finite() { x.abs() } else { 0.0 };
            peak = peak.max(a);
            sum += f64::from(a) * f64::from(a);
        }
        if let Ok(mut w) = self.0.try_lock() {
            w.peak = w.peak.max(peak);
            w.sum += sum;
            w.samples += (left.len() + right.len()) as u64;
        }
    }

    /// The level since the last take, `None` without a push in that window; `take` starts the next
    /// window (only the status line takes).
    pub fn read(&self, take: bool) -> Option<MixLevel> {
        let w = {
            let mut w = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if take { std::mem::take(&mut *w) } else { *w }
        };
        (w.samples > 0).then(|| MixLevel {
            peak_tenths: dbfs_tenths(f64::from(w.peak)),
            rms_tenths: dbfs_tenths((w.sum / w.samples as f64).sqrt()),
        })
    }
}

/// A linear level (1.0 = full scale) in tenths of a dBFS, never under [`SILENCE_TENTHS`].
fn dbfs_tenths(linear: f64) -> i32 {
    // log10(0) is -inf; the cast saturates and the floor takes it.
    ((200.0 * linear.log10()).round() as i32).max(SILENCE_TENTHS)
}

#[cfg(test)]
mod tests;
