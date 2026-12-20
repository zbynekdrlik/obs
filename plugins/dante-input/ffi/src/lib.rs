//! The C ABI under the OBS `dante_input` source (obs#1, camera-box#1485): one dlink device (dstack)
//! per OBS process: its RX into OBS sources, and since v0.4.27 (obs#41) optionally one OBS track out
//! on two TX channels ([`tx`]). The pump's [`Sink`] only copies each block into a lock-free ring; the
//! `dante-input-obs` thread ([`Feeder`]) hands it to the C callback as float planes. OBS takes its
//! source mutexes in that call, so it never runs inside the pump's block (1.33 ms at 96 kHz since dlink v0.6.20) (v0.3.0 on
//! strih-snv: blocks of up to 6.7 ms, past the 5 ms margin, skipped).
//! The device's own log (dlink's clock choice, subscriptions, errors) and the status line (1 s for 30 s, then 10 s) go to
//! the C log callback, so they land in the OBS log.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dlink::{Block, HostError, Kept, KeptState, Link, Map, Phase, Place, Process};

pub mod config;
pub mod status;
pub mod tray;
pub mod tx;

use config::InputConfig;
use status::Status;
use tx::TxIn;

/// OBS's log levels (util/base.h).
pub const LOG_ERROR: c_int = 100;
pub const LOG_WARNING: c_int = 200;
pub const LOG_INFO: c_int = 300;

/// The longest [`DanteInput::stop`] waits for a callback still inside the plugin.
pub const GATE_WAIT: Duration = Duration::from_secs(2);

/// How often the status line is logged (obs#1 log contract).
pub const STATUS_EVERY: Duration = Duration::from_secs(10);

/// The status line's cadence at start (camera-box#1485): every [`STATUS_START_EVERY`] for the
/// first [`STATUS_START_LINES`] lines, so a start skip is timed against the first packets and
/// camera-box's thread placement; then every [`STATUS_EVERY`].
pub const STATUS_START_EVERY: Duration = Duration::from_secs(1);
pub const STATUS_START_LINES: u32 = 30;

/// The wait before status line `n` (from 0).
pub fn status_wait(n: u32) -> Duration {
    if n < STATUS_START_LINES {
        STATUS_START_EVERY
    } else {
        STATUS_EVERY
    }
}

/// How often the feeder hands the ring's frames to OBS.
pub const FEED_EVERY: Duration = Duration::from_millis(2);

/// The ring between the pump and the feeder holds this much audio; a feeder that far behind loses
/// frames (counted as `obs_dropped`).
pub const RING_SECONDS: usize = 1;

/// The most frames one callback hands OBS (10 ms at 48 kHz).
pub const MAX_CHUNK: usize = 480;

/// `planes[c]` holds `frames` samples of channel `c`, -1.0 to 1.0. `timestamp_ns` is the play time
/// of the first frame on OBS's clock (`os_gettime_ns`): its block's play time from dlink (dstack#295)
/// plus the frames before it in the block; 0 while the device has no media clock (obs#53).
pub type AudioCb = unsafe extern "C" fn(
    opaque: *mut c_void,
    planes: *const *const f32,
    channels: u32,
    frames: u32,
    timestamp_ns: u64,
);

/// obs#53: a play time this far off its continuation is a jump (counted and logged, then followed).
pub const STAMP_JUMP_NS: u64 = 1_000_000;

/// Play-time entries the pump can queue ahead of the feeder (one per block).
pub const STAMP_SLOTS: usize = 8192;

/// obs#53: the largest skip in the blocks' media time (app frames) filled with silence; a larger or
/// backward jump is a schedule started again, not a skip. 0.1 s at 96 kHz, 0.2 s at 48 kHz (a pump
/// skip is a few blocks: 10.7 ms on stream-snv), and a bounded write on the pump thread: at 64
/// channels 614 400 samples, well under a block period.
pub const GAP_FILL_MAX_FRAMES: u64 = 9_600;
pub type LogCb = unsafe extern "C" fn(level: c_int, msg: *const c_char);

/// obs#94 (camera-box#1527): the mix probe plugin.c hands the device. It writes the OBS mix's counts
/// for the dante-input sources, each the worst of the device's sources alive now: the ticks a source
/// sat out, its buffer short of the tick (libobs `obs_source_get_audio_short_ticks`), and the mix
/// guard's re-anchors of a source behind the window (`obs_source_get_audio_mixed_late_events`).
pub type MixProbeCb =
    unsafe extern "C" fn(opaque: *mut c_void, short_ticks: *mut u64, mixed_late: *mut u64);

/// The mix's counts the probe reads.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MixCounts {
    pub short_ticks: u64,
    pub mixed_late: u64,
}

/// The probe and its `opaque` (as an address: the status thread calls it, the plugin keeps it valid
/// until dante_input_stop); `None` until plugin.c sets one.
#[derive(Debug, Default)]
pub struct MixProbe(Mutex<Option<(MixProbeCb, usize)>>);

impl MixProbe {
    pub fn set(&self, probe: Option<(MixProbeCb, *mut c_void)>) {
        if let Ok(mut p) = self.0.lock() {
            *p = probe.map(|(cb, opaque)| (cb, opaque as usize));
        }
    }

    /// The mix's counts now; 0s without a probe.
    pub fn read(&self) -> MixCounts {
        let probe = self.0.lock().ok().and_then(|p| *p);
        let mut c = MixCounts::default();
        if let Some((cb, opaque)) = probe {
            // SAFETY: the plugin's contract (dante_input_set_mix_probe): valid until the stop; the
            // two out-pointers are live locals.
            unsafe { cb(opaque as *mut c_void, &mut c.short_ticks, &mut c.mixed_late) };
        }
        c
    }
}

static LOG: OnceLock<LogCb> = OnceLock::new();

/// obs#163: sets the calling thread's nice to `nice` (Linux: nice is per thread, and every thread
/// it starts afterwards inherits it) and logs the outcome for `whose` threads. 0 leaves the thread
/// at the nice it started with. A refusal (RLIMIT_NICE) is a warning: the threads run on at the nice they have.
fn take_nice(nice: i32, whose: &str) {
    if nice == 0 {
        log(
            LOG_INFO,
            &format!(
                "dante-input threads: {whose} keep the nice they start with (thread_nice = 0, obs#163)"
            ),
        );
        return;
    }
    // SAFETY: plain syscalls on the calling thread (who 0), no pointers.
    let set = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) };
    if set == 0 {
        log(
            LOG_INFO,
            &format!("dante-input threads: {whose} at nice {nice} (thread_nice, obs#163)"),
        );
    } else {
        let err = std::io::Error::last_os_error();
        // SAFETY: as above.
        let now = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        log(
            LOG_WARNING,
            &format!(
                "dante-input threads: nice {nice} refused for {whose}: {err} -- they run at nice {now} (obs#163)"
            ),
        );
    }
}

/// Logs `msg` through the C callback (stderr before one is set).
pub fn log(level: c_int, msg: &str) {
    let line = CString::new(msg.replace('\0', " ")).unwrap_or_default();
    match LOG.get() {
        // SAFETY: the callback is the plugin's, set once and valid for the process.
        Some(cb) => unsafe { cb(level, line.as_ptr()) },
        None => eprintln!("{msg}"),
    }
}

/// tracing's lines (dlink and dstack log with tracing) into the C log, one line per event.
struct LineWriter {
    level: c_int,
    buf: Vec<u8>,
}

impl Write for LineWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.buf);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            log(self.level, &format!("dante-input dlink: {line}"));
        }
    }
}

struct MakeLineWriter;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeLineWriter {
    type Writer = LineWriter;
    fn make_writer(&'a self) -> LineWriter {
        LineWriter {
            level: LOG_INFO,
            buf: Vec::new(),
        }
    }
    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> LineWriter {
        let level = match *meta.level() {
            tracing::Level::ERROR => LOG_ERROR,
            tracing::Level::WARN => LOG_WARNING,
            _ => LOG_INFO,
        };
        LineWriter {
            level,
            buf: Vec::new(),
        }
    }
}

/// Sets the C log callback and routes tracing into it. Only the first call counts.
///
/// # Safety
/// `cb` must stay callable from any thread for the life of the process.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_set_log(cb: LogCb) {
    if LOG.set(cb).is_ok() {
        let sub = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_target(true)
            .with_max_level(tracing::Level::INFO)
            .with_writer(MakeLineWriter)
            .finish();
        if tracing::subscriber::set_global_default(sub).is_err() {
            log(
                LOG_WARNING,
                "dante-input start: a tracing subscriber was already set; dlink's own lines are not forwarded",
            );
        }
    }
}

/// Lets blocks through to the plugin until closed. Closing waits, bounded, for a callback still
/// inside the plugin; no lock is held across the callback, so nothing it locks can deadlock it.
#[derive(Debug)]
pub struct Gate {
    open: AtomicBool,
    in_flight: AtomicU32,
}

/// One callback inside the gate; leaving drops the count.
pub struct Pass<'a>(&'a Gate);

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gate {
    pub fn new() -> Arc<Gate> {
        Arc::new(Gate {
            open: AtomicBool::new(true),
            in_flight: AtomicU32::new(0),
        })
    }

    /// A pass while the gate is open. The count goes up before the check, so a close that sees
    /// no callback in flight sees every later one refused.
    pub fn enter(&self) -> Option<Pass<'_>> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let pass = Pass(self);
        self.open.load(Ordering::SeqCst).then_some(pass)
    }

    /// Closes the gate and waits up to `wait` for the callbacks in flight; false if one is still
    /// inside after that.
    pub fn close(&self, wait: Duration) -> bool {
        self.open.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + wait;
        while self.in_flight.load(Ordering::SeqCst) != 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

/// The C callback and its argument, sent to the feeder thread.
struct Target {
    cb: AudioCb,
    opaque: *mut c_void,
}

// SAFETY: the plugin's callback is thread-safe (it locks its own state) and `opaque` lives until
// dante_input_stop returns, which ends the feeder first.
unsafe impl Send for Target {}

/// The feed's counts: written by the pump and the feeder, read by the status thread.
#[derive(Debug, Default)]
pub struct Feed {
    /// Frames handed to OBS.
    pub delivered: AtomicU64,
    /// Frames the pump could not queue: the ring was full (the feeder a second behind).
    pub dropped: AtomicU64,
    /// The longest callback into OBS, ns.
    pub max_obs_ns: AtomicU64,
    /// Chunks whose play time was more than [`STAMP_JUMP_NS`] off its continuation (obs#53).
    pub stamp_jumps: AtomicU64,
    /// Play times the pump could not queue: the stamp ring was full (obs#53).
    pub stamps_dropped: AtomicU64,
    /// Play times that were negative or overflowed: handed as 0 (the system clock) (obs#53).
    pub bad_stamps: AtomicU64,
    /// Skips in the blocks' media time (blocks the engine skipped) filled with silence (obs#53).
    pub gaps: AtomicU64,
    /// Their frames (app rate).
    pub gap_frames: AtomicU64,
    /// Skips the full ring had no room to fill: OBS's timeline lost their frames (obs#53).
    pub gaps_unfilled: AtomicU64,
    /// obs#94 (camera-box#1527): the smallest lead of a stamped chunk at the hand-off to OBS (the
    /// end of its audio, stamp + length, less the time now), since the status loop last took it.
    pub min_lead: MinLead,
    /// obs#94: the OBS mix's own count of ticks that left a dante-input source out (its buffer
    /// short of the tick): the status line's late_to_mix. A lead <= 0 is no such verdict: on the
    /// CI soak (FIXED 0 ms, no tone break) chunks routinely came ~80 µs after their end and every
    /// one was mixed; only libobs knows its tick's deadline.
    pub mix_probe: MixProbe,
    /// obs#96: the feeder thread, set once it runs; the pump unparks it after each block it writes
    /// (an atomic store and a futex wake: no lock, no allocation), so a chunk never waits for the
    /// feeder's FEED_EVERY poll.
    pub feeder_thread: std::sync::OnceLock<std::thread::Thread>,
}

/// obs#94: the smallest lead (a chunk's end stamp - os_gettime_ns at the hand-off), ns, of a window
/// of chunks.
/// `i64::MAX` = no stamped chunk in the window. The feeder writes it, the status loop takes it.
#[derive(Debug)]
pub struct MinLead(AtomicI64);

impl Default for MinLead {
    fn default() -> Self {
        MinLead(AtomicI64::new(i64::MAX))
    }
}

impl MinLead {
    /// One stamped chunk's lead, ns.
    pub fn note(&self, lead_ns: i64) {
        self.0.fetch_min(lead_ns, Ordering::Relaxed);
    }

    /// The window's smallest lead, µs, without ending the window; `None` before a stamped chunk.
    pub fn peek_us(&self) -> Option<i64> {
        Self::us(self.0.load(Ordering::Relaxed))
    }

    /// The window's smallest lead, µs, and a new window; `None` with no stamped chunk in it.
    pub fn take_us(&self) -> Option<i64> {
        Self::us(self.0.swap(i64::MAX, Ordering::Relaxed))
    }

    fn us(ns: i64) -> Option<i64> {
        (ns != i64::MAX).then(|| ns.div_euclid(1_000))
    }
}

/// OBS's clock, ns: `os_gettime_ns` is CLOCK_MONOTONIC on Linux, the clock of dlink's
/// `Block::play_at` and so of every chunk's stamp.
pub fn obs_now_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a valid out pointer; CLOCK_MONOTONIC always exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec)
}

/// A block's play time (dlink's `Block::play_at`, ns on OBS's clock) at its first frame's index in
/// the ring's frame count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub frame: u64,
    pub ns: i64,
}

/// The play times beside the ring, one per block that had one; `slots` entries
/// ([`STAMP_SLOTS`] on a device).
pub fn stamps(slots: usize) -> (rtrb::Producer<Stamp>, rtrb::Consumer<Stamp>) {
    rtrb::RingBuffer::new(slots.max(1))
}

/// The ring between the pump and the feeder: `channels` interleaved samples per frame,
/// `frames` frames.
pub fn ring(channels: usize, frames: usize) -> (rtrb::Producer<f32>, rtrb::Consumer<f32>) {
    rtrb::RingBuffer::new(channels.max(1) * frames.max(1))
}

/// The ring's writing end: the sample ring, the stamp ring and the frames queued so far. It
/// outlives each device the keeper starts (obs#138): every start's [`Sink`] writes the same ring,
/// so the feeder and OBS see one timeline.
struct Writer {
    ring: rtrb::Producer<f32>,
    stamps: rtrb::Producer<Stamp>,
    /// Frames queued so far: the next block's first frame index.
    written: u64,
    /// The newest start's sink ([`Sink::again`] bumps it): an older sink writes nothing.
    current: u64,
}

/// The device's processor, on the pump thread: each block's f64 channels into the ring as
/// interleaved f32 frames. No allocation, no call out; the writer's lock is uncontended (one
/// device runs at a time, obs#138), taken with `try_lock`, never waited for.
pub struct Sink {
    writer: Arc<Mutex<Writer>>,
    /// This sink's start: it writes only while it is the writer's `current`.
    generation: u64,
    /// The media start the next block continues at (the last block's start + its frames).
    next_start: Option<u64>,
    channels: usize,
    feed: Arc<Feed>,
}

impl Sink {
    pub fn new(
        ring: rtrb::Producer<f32>,
        stamps: rtrb::Producer<Stamp>,
        channels: usize,
        feed: Arc<Feed>,
    ) -> Sink {
        Sink {
            writer: Arc::new(Mutex::new(Writer {
                ring,
                stamps,
                written: 0,
                current: 0,
            })),
            generation: 0,
            next_start: None,
            channels,
            feed,
        }
    }

    /// obs#138: the processor of the keeper's next start, on the same ring. Its media timeline is
    /// a new device's, so no skip is filled from the last device's blocks.
    pub fn again(&self) -> Sink {
        let generation = {
            let mut w = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            w.current += 1;
            w.current
        };
        Sink {
            writer: Arc::clone(&self.writer),
            generation,
            next_start: None,
            channels: self.channels,
            feed: Arc::clone(&self.feed),
        }
    }
}

/// obs#53: `frames` frames of silence for blocks the engine skipped, so OBS's timeline stays
/// contiguous (its stamp-placed ASRC would otherwise see the next block early and slew).
fn fill(w: &mut Writer, n: usize, feed: &Feed, frames: u64) {
    let Ok(count) = usize::try_from(frames) else {
        return;
    };
    let Ok(mut chunk) = w.ring.write_chunk_uninit(count * n) else {
        feed.gaps_unfilled.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let (a, b) = chunk.as_mut_slices();
    for slot in a.iter_mut().chain(b.iter_mut()) {
        slot.write(0.0);
    }
    // SAFETY: every slot of the chunk was written above.
    unsafe { chunk.commit_all() };
    w.written += frames;
    feed.gaps.fetch_add(1, Ordering::Relaxed);
    feed.gap_frames.fetch_add(frames, Ordering::Relaxed);
}

impl Process for Sink {
    fn process(&mut self, block: &mut Block<'_>) {
        let frames = block.frames();
        let start = block.start();
        // obs#138: a device the keeper left running past its stop (`Stopped::StillRunning`) while
        // the next one writes: never two writers on the ring; this block is dropped, counted.
        let mut guard = match self.writer.try_lock() {
            Ok(g) => g,
            // A panic on an earlier pump leaves the ring itself whole: keep writing.
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                self.feed
                    .dropped
                    .fetch_add(frames as u64, Ordering::Relaxed);
                return;
            }
        };
        let w = &mut *guard;
        // A device the keeper left running past its stop wakes after the next start's sink was
        // made: its blocks are dropped, counted, never written beside the new device's.
        if w.current != self.generation {
            self.feed
                .dropped
                .fetch_add(frames as u64, Ordering::Relaxed);
            return;
        }
        if let (Some(st), Some(want)) = (start, self.next_start)
            && st > want
            && st - want <= GAP_FILL_MAX_FRAMES
        {
            fill(w, self.channels, &self.feed, st - want);
        }
        // The timeline is written up to this block's start now (a skip filled, or a schedule
        // started again). A block the full ring drops leaves it there, so the next block fills the
        // dropped frames with silence if the ring has room by then (obs#53).
        self.next_start = start;
        let n = self.channels;
        let have = block.inputs().min(n);
        let Ok(mut chunk) = w.ring.write_chunk_uninit(frames * n) else {
            self.feed
                .dropped
                .fetch_add(frames as u64, Ordering::Relaxed);
            return;
        };
        self.next_start = start.map(|st| st + frames as u64);
        let (a, b) = chunk.as_mut_slices();
        for (i, slot) in a.iter_mut().chain(b.iter_mut()).enumerate() {
            let (f, c) = (i / n, i % n);
            let x = if c < have {
                block.input(c)[f] as f32
            } else {
                0.0
            };
            slot.write(x);
        }
        // SAFETY: every slot of the chunk was written above.
        unsafe { chunk.commit_all() };
        if let Some(ns) = block.play_at() {
            // A full stamp ring (a feeder a long way behind) loses this one, counted: the feeder
            // carries the last play time on by the sample count until the next.
            if w.stamps
                .push(Stamp {
                    frame: w.written,
                    ns,
                })
                .is_err()
            {
                self.feed.stamps_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
        w.written += frames as u64;
        drop(guard);
        // obs#96: hand the block to OBS now, not at the feeder's next poll
        if let Some(t) = self.feed.feeder_thread.get() {
            t.unpark();
        }
    }
}

/// The OBS side, on the `dante-input-obs` thread: the ring's whole frames to the C callback as
/// planes of at most [`MAX_CHUNK`] frames, behind the gate.
pub struct Feeder {
    target: Target,
    ring: rtrb::Consumer<f32>,
    stamps: rtrb::Consumer<Stamp>,
    /// The app rate of the ring's frames.
    rate: u32,
    /// Frames handed so far: the next chunk's first frame index.
    read: u64,
    /// The latest play time at or before `read`.
    anchor: Option<Stamp>,
    /// Where the last chunk's stamp continues (its stamp + its frames), for the jump check.
    continues: Option<u64>,
    /// Chunks handed with no play time (the system clock) since the last one with a play time.
    unstamped: u64,
    /// Whether a chunk ever carried a play time.
    stamped_once: bool,
    /// `stamps_dropped` last logged.
    dropped_logged: u64,
    /// `gaps` last logged.
    gaps_logged: u64,
    /// `gaps_unfilled` last logged.
    unfilled_logged: u64,
    /// obs#56: stamp by the sample count from the first play time (`rx_stamps = "count"`).
    counting: bool,
    /// obs#96: added to every stamped chunk (`rx_stamp_margin_ms`), ns; 0 = dlink's play time.
    margin_ns: i64,
    /// The first play time, the count's origin.
    count_from: Option<Stamp>,
    planes: Vec<Vec<f32>>,
    ptrs: Vec<*const f32>,
    feed: Arc<Feed>,
    /// Closed by [`DanteInput::stop`]: no callback reaches the plugin after that.
    gate: Arc<Gate>,
}

// SAFETY: `ptrs` only ever points into `planes`, owned by the same value.
unsafe impl Send for Feeder {}

impl Feeder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cb: AudioCb,
        opaque: *mut c_void,
        ring: rtrb::Consumer<f32>,
        stamps: rtrb::Consumer<Stamp>,
        channels: usize,
        rate: u32,
        feed: Arc<Feed>,
        gate: Arc<Gate>,
    ) -> Feeder {
        Feeder {
            target: Target { cb, opaque },
            ring,
            stamps,
            rate: rate.max(1),
            read: 0,
            anchor: None,
            continues: None,
            unstamped: 0,
            stamped_once: false,
            dropped_logged: 0,
            gaps_logged: 0,
            unfilled_logged: 0,
            counting: false,
            count_from: None,
            margin_ns: 0,
            planes: vec![vec![0.0; MAX_CHUNK]; channels],
            ptrs: vec![std::ptr::null(); channels],
            feed,
            gate,
        }
    }

    /// obs#96: stamp every stamped chunk `ns` after its play time (`rx_stamp_margin_ms`).
    pub fn stamp_margin_ns(mut self, ns: i64) -> Feeder {
        self.margin_ns = ns.max(0);
        self
    }

    /// obs#56 (dstack#303 bisect): stamp each chunk by the sample count from the first play time
    /// instead of its own play time (`rx_stamps = "count"`).
    pub fn counting(mut self) -> Feeder {
        self.counting = true;
        self
    }

    /// ns of `frames` frames at the app rate.
    fn frames_ns(&self, frames: u64) -> u64 {
        frames.saturating_mul(1_000_000_000) / u64::from(self.rate)
    }

    /// The play time of frame `read` (its block's, plus the frames before it in the block), 0
    /// without one (plugin.c then stamps with os_gettime_ns). A jump off the last chunk's
    /// continuation, the switch between the two clocks, a lost or a bad play time are counted
    /// and logged (obs#53).
    fn stamp(&mut self, frames: usize) -> u64 {
        while let Ok(s) = self.stamps.peek() {
            if s.frame > self.read {
                break;
            }
            self.anchor = Some(*s);
            let _ = self.stamps.pop();
        }
        let unfilled = self.feed.gaps_unfilled.load(Ordering::Relaxed);
        if unfilled > self.unfilled_logged {
            log(
                LOG_WARNING,
                &format!(
                    "dante-input timing: {} skip(s) found the ring full and were not filled with silence; OBS's timeline lost them (obs#53, {unfilled} in all)",
                    unfilled - self.unfilled_logged,
                ),
            );
            self.unfilled_logged = unfilled;
        }
        let gaps = self.feed.gaps.load(Ordering::Relaxed);
        if gaps > self.gaps_logged {
            let frames = self.feed.gap_frames.load(Ordering::Relaxed);
            log(
                LOG_WARNING,
                &format!(
                    "dante-input timing: the device skipped blocks; {} gap(s) filled with silence so OBS's timeline stays contiguous ({frames} frames, {:.3} ms in all; obs#53)",
                    gaps - self.gaps_logged,
                    self.frames_ns(frames) as f64 / 1e6,
                ),
            );
            self.gaps_logged = gaps;
        }
        let dropped = self.feed.stamps_dropped.load(Ordering::Relaxed);
        if dropped > self.dropped_logged {
            log(
                LOG_WARNING,
                &format!(
                    "dante-input timing: {} play time(s) could not be queued (the feeder fell behind); chunks run on by the sample count until the next (obs#53, {dropped} in all)",
                    dropped - self.dropped_logged,
                ),
            );
            self.dropped_logged = dropped;
        }
        // obs#56: counting stamps from the first play time; the rest of the path (the bad-stamp
        // count, the clock switch, the jump check) is the same for both modes.
        let base = if self.counting {
            if self.count_from.is_none() {
                self.count_from = self.anchor;
            }
            self.count_from
        } else {
            self.anchor
        };
        let ts = match base {
            None => 0,
            Some(a) => {
                // A play time of 0 or less is no time on OBS's clock, whatever frames follow it.
                let off = i64::try_from(self.frames_ns(self.read - a.frame)).ok();
                match off.and_then(|o| a.ns.checked_add(o)).map(u64::try_from) {
                    Some(Ok(ts)) if ts != 0 && a.ns > 0 => ts,
                    _ => {
                        // A bad base is not kept: the next play time becomes the count's origin.
                        self.count_from = None;
                        let bad = self.feed.bad_stamps.fetch_add(1, Ordering::Relaxed) + 1;
                        if bad <= 10 || bad.is_multiple_of(100) {
                            log(
                                LOG_WARNING,
                                &format!(
                                    "dante-input timing: a block's play time {} ns is no time on OBS's clock; the system clock stamps it (obs#53, {bad} in all)",
                                    a.ns,
                                ),
                            );
                        }
                        0
                    }
                }
            }
        };
        if ts == 0 {
            if self.stamped_once && self.unstamped == 0 {
                log(
                    LOG_WARNING,
                    "dante-input timing: no play time from dlink; the system clock stamps the chunks until it returns (obs#53)",
                );
            }
            self.unstamped += 1;
            self.continues = None;
            return 0;
        }
        if self.unstamped > 0 || !self.stamped_once {
            log(
                LOG_INFO,
                &format!(
                    "dante-input timing: chunks carry dlink's play time from here on ({} chunk(s) before it were stamped by the system clock) (obs#53)",
                    self.unstamped,
                ),
            );
            self.unstamped = 0;
            self.stamped_once = true;
        }
        if let Some(cont) = self.continues {
            let off = ts.abs_diff(cont);
            if off > STAMP_JUMP_NS {
                let jumps = self.feed.stamp_jumps.fetch_add(1, Ordering::Relaxed) + 1;
                if jumps <= 10 || jumps.is_multiple_of(100) {
                    log(
                        LOG_WARNING,
                        &format!(
                            "dante-input timing: a block's play time is {:.3} ms {} its continuation; OBS's stamp-placed ASRC moves the audio to it at 1 ms/s only if it is 10 ms or more and persists 1 s (obs#53, {jumps} jump(s))",
                            off as f64 / 1e6,
                            if ts > cont { "after" } else { "before" },
                        ),
                    );
                }
            }
        }
        self.continues = Some(ts.saturating_add(self.frames_ns(frames as u64)));
        ts
    }

    /// Hands every whole frame queued now to OBS; the frames handed, `None` once the gate is
    /// closed (nothing handed).
    pub fn drain(&mut self) -> Option<usize> {
        let n = self.planes.len();
        let mut handed = 0;
        loop {
            let frames = (self.ring.slots() / n.max(1)).min(MAX_CHUNK);
            if frames == 0 || n == 0 {
                return Some(handed);
            }
            // The guard holds its own handle on the gate, so `self` stays free for the stamp.
            let gate = Arc::clone(&self.gate);
            let pass = gate.enter()?;
            let Ok(chunk) = self.ring.read_chunk(frames * n) else {
                return Some(handed);
            };
            let (a, b) = chunk.as_slices();
            for (i, &x) in a.iter().chain(b).enumerate() {
                self.planes[i % n][i / n] = x;
            }
            chunk.commit_all();
            for (p, plane) in self.ptrs.iter_mut().zip(&self.planes) {
                *p = plane.as_ptr();
            }
            let ts = self.stamp(frames);
            // obs#96: the hand-off margin moves every stamped chunk later by the same amount (a
            // stamp of 0 stays 0: plugin.c stamps it with the time now)
            let ts = if ts != 0 {
                ts.saturating_add(self.margin_ns as u64)
            } else {
                0
            };
            if ts != 0 {
                // obs#94: how long before its audio ENDS (its stamp + its length, where the next
                // chunk starts) this chunk reaches OBS, taken as the feeder passes it on, before
                // the callback. A mix tick needs a chunk only by its end, so a chunk handed after
                // its first sample's time still makes the tick that ends after it (0 = no stamp:
                // plugin.c stamps it with the time now, so it has no lead to measure).
                let end = ts.saturating_add(self.frames_ns(frames as u64));
                let lead = i64::try_from(end)
                    .unwrap_or(i64::MAX)
                    .saturating_sub(obs_now_ns());
                self.feed.min_lead.note(lead);
            }
            self.read += frames as u64;
            let t = Instant::now();
            // SAFETY: the planes outlive the call; the callback copies them
            // (obs_source_output_audio).
            unsafe {
                (self.target.cb)(
                    self.target.opaque,
                    self.ptrs.as_ptr(),
                    n as u32,
                    frames as u32,
                    ts,
                )
            };
            let took = u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
            drop(pass);
            self.feed.max_obs_ns.fetch_max(took, Ordering::Relaxed);
            self.feed
                .delivered
                .fetch_add(frames as u64, Ordering::Relaxed);
            handed += frames;
        }
    }
}

/// The feeder thread: drains each time the pump wakes it after a block (obs#96), and at least every
/// [`FEED_EVERY`], until stopped or the gate closes.
fn feed_loop(mut feeder: Feeder, stop: &AtomicBool, nice: i32) {
    take_nice(nice, "the feeder dante-input-obs");
    let _ = feeder.feed.feeder_thread.set(std::thread::current());
    while !stop.load(Ordering::Acquire) {
        if feeder.drain().is_none() {
            return;
        }
        std::thread::park_timeout(FEED_EVERY);
    }
}

/// The running device, its status thread and the stop signal.
pub struct DanteInput {
    link: Arc<Mutex<Option<Kept>>>,
    channels: u32,
    rate: u32,
    feed: Arc<Feed>,
    gate: Arc<Gate>,
    stop: mpsc::Sender<()>,
    status: Option<JoinHandle<()>>,
    feed_stop: Arc<AtomicBool>,
    feeder: Option<JoinHandle<()>>,
    /// The TX's OBS side (obs#41); `None` without TX.
    tx: Option<Arc<TxIn>>,
}

impl DanteInput {
    /// Starts the device of the config at `path`, its RX blocks into `cb`.
    /// `obs_rate` is OBS's audio rate (0 when unknown): the blocks' rate unless the file sets one.
    pub fn start(
        path: &Path,
        obs_rate: u32,
        cb: AudioCb,
        opaque: *mut c_void,
    ) -> Result<DanteInput, String> {
        let cfg = InputConfig::load(path)?;
        let link_cfg = cfg.dlink(obs_rate);
        let rate = cfg.app_rate(obs_rate);
        log(
            LOG_INFO,
            &format!(
                "dante-input start: config={} name={} iface={} network_latency_ms={:?} receive_buffer_ms={:?} obs_rate={obs_rate} sample_rate={rate} device_rate={} converts={} rx={:?} tx={:?} tx_track={} ports={:?}/{:?}/{:?} rx_port_base={:?} tx_port_base={:?} subscriptions={} state_file={}",
                path.display(),
                cfg.name,
                cfg.iface,
                cfg.network_latency_ms,
                cfg.receive_buffer_ms,
                link_cfg.device_rate(),
                link_cfg.converts(),
                cfg.rx,
                cfg.tx,
                cfg.tx_track(),
                cfg.arc_port,
                cfg.cmc_port,
                cfg.flows_port,
                cfg.rx_port_base,
                cfg.tx_port_base,
                cfg.subscribe.len(),
                cfg.state_file.as_deref().unwrap_or(Path::new("")).display(),
            ),
        );
        let split = cfg
            .split(obs_rate)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        log(
            LOG_INFO,
            &format!(
                "dante-input start: latency split dante_latency_ns={} rx_path_ns={} tx_path_ns={}",
                split.latency_ns, split.rx_path_ns, split.tx_path_ns,
            ),
        );
        let n = cfg.rx.len();
        let feed = Arc::new(Feed::default());
        let gate = Gate::new();
        let rate_frames = usize::try_from(rate).unwrap_or(usize::MAX);
        let (producer, consumer) = ring(n, rate_frames.saturating_mul(RING_SECONDS));
        let (stamp_in, stamp_out) = stamps(STAMP_SLOTS);
        let sink = Sink::new(producer, stamp_in, n, Arc::clone(&feed));
        let feeder = Feeder::new(
            cb,
            opaque,
            consumer,
            stamp_out,
            n,
            rate,
            Arc::clone(&feed),
            Arc::clone(&gate),
        );
        if let Some(ppm) = cfg.test_clock_ppm {
            log(
                LOG_WARNING,
                &format!(
                    "dante-input start: TEST CLOCK: the device runs on the system clock skewed {ppm} ppm, not PTP (test_clock_ppm, {}=1; the CI soak only, obs#57)",
                    config::TEST_CLOCK_ENV,
                ),
            );
        }
        let feeder = match cfg.rx_stamps {
            config::RxStamps::PlayAt => feeder,
            config::RxStamps::Count => feeder.counting(),
        };
        let margin_ns = cfg.rx_stamp_margin_ns();
        let feeder = feeder.stamp_margin_ns(margin_ns);
        if margin_ns != 0 {
            log(
                LOG_INFO,
                &format!(
                    "dante-input start: every RX chunk is stamped {:.3} ms after dlink's play time (rx_stamp_margin_ms, a hand-off margin for OBS's mix; obs#96)",
                    margin_ns as f64 / 1e6,
                ),
            );
        }
        log(
            LOG_INFO,
            &format!(
                "dante-input start: RX stamps {} (rx_stamps; obs#53, obs#56)",
                match cfg.rx_stamps {
                    config::RxStamps::PlayAt => "play_at: each chunk's play time from dlink",
                    config::RxStamps::Count =>
                        "count: the sample count from the first play time (the dstack#303 bisect)",
                },
            ),
        );
        let tx_in = match cfg.tx_track() {
            0 => None,
            track => {
                let obs = cfg.obs_side_rate(obs_rate);
                let buffer = link_cfg
                    .bridge_buffer()
                    .ok_or("the TX has no app buffer (Config::app_buffer)")?;
                let (i, o) = tx::tx(track, obs, rate, buffer)?;
                log(
                    LOG_INFO,
                    &format!(
                        "dante-input start: TX of OBS track {track} on {:?}: OBS {obs} Hz into a FIFO held at {} ms (the app buffer) by dlink's ASRC player, read at {rate} Hz; tx_path_ns={} obs_to_wire_ns={}",
                        cfg.tx,
                        i.target_ms(),
                        split.tx_path_ns,
                        split.tx_path_ns + buffer.target_ns(),
                    ),
                );
                // The pull made here proves the rate conversion at the start; each device start
                // makes its own (obs#138).
                drop(o);
                Some(Arc::new(i))
            }
        };
        // obs#138 (dstack#537): dlink's keeper starts the device once its interface has its IPv4
        // address, tries a failed start again every 5 s and starts it again on a new address or
        // after an end by itself. `spawn` returns at once, so OBS's source registers either way.
        // Each start builds its processor and TX pull anew on the same ring and FIFO.
        // The pump runs the RX ring (`Sink`); with TX, the device's TX thread fills the TX
        // channels from OBS's FIFO itself (obs#76, dlink's TX pull, dstack#363).
        let place = Place::Iface(cfg.iface.clone());
        let n_tx = cfg.tx.len();
        let (name, iface) = (cfg.name.clone(), cfg.iface.clone());
        let tx_starts = tx_in.clone();
        // dtray's obs line: the hand-off to OBS, on dlink's own status thread.
        let tray_feed = Arc::clone(&feed);
        let tray = Arc::new(Mutex::new(tray::Tray::new(rate, Instant::now())));
        let mut started = 0u64;
        // obs#163: the keeper calls `start` on its own thread, dlink-kept; every thread dlink starts
        // there (the pump, RX, TX, PTP, the device and mDNS threads) inherits its nice. Once,
        // before the first start; a restart runs on the same thread.
        let thread_nice = cfg.thread_nice();
        let mut niced = false;
        let start = move |place: &Place| -> Result<Link, HostError> {
            if !niced {
                niced = true;
                take_nice(
                    thread_nice,
                    "dlink-kept and every thread dlink starts on it (pump, RX, TX, PTP, device, mDNS)",
                );
            }
            let map = Map {
                rx: (0..n).collect(),
                tx: (0..n_tx).collect(),
            };
            let sink = sink.again();
            let link = match &tx_starts {
                Some(t) => {
                    let pull = t.pull().map_err(HostError::Setup)?;
                    Link::start_tx_pulling(&link_cfg, place, map, sink, pull)
                }
                None => Link::start(&link_cfg, place, map, sink),
            }?;
            let (tray_feed, tray) = (Arc::clone(&tray_feed), Arc::clone(&tray));
            link.set_app_status(move || {
                let counts = tray::Counts {
                    delivered: tray_feed.delivered.load(Ordering::Relaxed),
                    dropped: tray_feed.dropped.load(Ordering::Relaxed),
                    max_obs_ns: tray_feed.max_obs_ns.load(Ordering::Relaxed),
                };
                match tray.lock() {
                    Ok(mut t) => t.app_status(counts, Instant::now()),
                    Err(_) => r#"{"line":"OBS: status lock poisoned","state":"error"}"#.to_owned(),
                }
            });
            started += 1;
            log(
                LOG_INFO,
                &format!(
                    "dante-input kept: the device runs (start {started}): device {name} running on {iface}, {n} RX channels, {n_tx} TX channels"
                ),
            );
            Ok(link)
        };
        let kept = Kept::spawn(place, start)
            .map_err(|e| format!("the device's keeper did not start: {e}"))?;
        log(
            LOG_INFO,
            &format!(
                "dante-input start: device {} kept on {} (dlink::Kept, obs#138): it runs once the interface has its IPv4 address, a failed start is tried again every 5 s, a new address or an end by itself starts it again; dtray shows the OBS hand-off (error on a dropped frame, warn after 2 s without audio)",
                cfg.name, cfg.iface,
            ),
        );
        let link = Arc::new(Mutex::new(Some(kept)));
        let (stop, stopped) = mpsc::channel();
        let watched = Arc::clone(&link);
        let counted = Arc::clone(&feed);
        let tx_counted = tx_in.clone();
        let spawned = std::thread::Builder::new()
            .name("dante-input-status".into())
            .spawn(move || status_loop(&watched, &stopped, &counted, tx_counted.as_deref()));
        let feed_stop = Arc::new(AtomicBool::new(false));
        let mut d = DanteInput {
            link,
            channels: n as u32,
            rate,
            feed,
            gate,
            stop,
            status: None,
            feed_stop: Arc::clone(&feed_stop),
            feeder: None,
            tx: tx_in,
        };
        match spawned {
            Ok(t) => d.status = Some(t),
            Err(e) => {
                // No device without its status line: stop it, the gate closed first.
                d.stop();
                return Err(format!("the status thread did not start: {e}"));
            }
        }
        let fed = std::thread::Builder::new()
            .name("dante-input-obs".into())
            .spawn(move || feed_loop(feeder, &feed_stop, thread_nice));
        match fed {
            Ok(t) => d.feeder = Some(t),
            Err(e) => {
                d.stop();
                return Err(format!("the OBS feeder thread did not start: {e}"));
            }
        }
        log(
            LOG_INFO,
            &format!(
                "dante-input start: the pump queues into a {RING_SECONDS} s ring; dante-input-obs hands each block to OBS as the pump writes it (woken, obs#96), at least every {} ms",
                FEED_EVERY.as_millis()
            ),
        );
        Ok(d)
    }

    pub fn channels(&self) -> u32 {
        self.channels
    }

    /// The device's sample rate, Hz: every block's.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// The device's counts now; `None` once it is stopped.
    pub fn status(&self) -> Option<Status> {
        status_of(&self.link, &self.feed, self.tx.as_deref(), false)
    }

    /// obs#94: the OBS mix's short-tick probe for the status line (`None` clears it).
    pub fn set_mix_probe(&self, probe: Option<(MixProbeCb, *mut c_void)>) {
        self.feed.mix_probe.set(probe);
    }

    /// The OBS track the TX carries, from 1; 0 without TX.
    pub fn tx_track(&self) -> u32 {
        self.tx.as_ref().map_or(0, |t| t.track())
    }

    /// The rate OBS hands the TX track at, Hz; 0 without TX.
    pub fn tx_rate(&self) -> u32 {
        self.tx.as_ref().map_or(0, |t| t.rate())
    }

    /// OBS's track planes into the TX (OBS's audio thread only); nothing without TX.
    pub fn tx_push(&self, planes: &[&[f32]], frames: usize) {
        if let Some(t) = &self.tx {
            t.push(planes, frames);
        }
    }

    /// dlink's status JSON (what dtray reads), the obs part as `app`; `None` once stopped.
    pub fn device_status(&self) -> Option<String> {
        self.link.lock().ok()?.as_ref()?.with(Link::status)
    }

    /// obs#138: the keeper's phase, starts, last error and looks; `None` once stopped.
    pub fn kept(&self) -> Option<KeptState> {
        Some(self.link.lock().ok()?.as_ref()?.state())
    }

    /// Why the device ended by itself, if it did.
    pub fn ended(&self) -> Option<String> {
        self.link.lock().ok()?.as_ref()?.with(Link::ended)?
    }

    /// Closes the gate (no callback reaches the plugin after this; one in flight is waited for),
    /// ends the feeder, stops the status thread, then the device (its goodbyes sent).
    pub fn stop(mut self) {
        let closed = self.gate.close(GATE_WAIT);
        self.feed_stop.store(true, Ordering::Release);
        if closed {
            if let Some(t) = self.feeder.take() {
                let _ = t.join();
            }
        } else {
            // The feeder is stuck inside OBS: left to end on its own, it reaches OBS no more.
            log(
                LOG_ERROR,
                &format!(
                    "dante-input error: a block was still inside OBS {} ms after the stop; going on",
                    GATE_WAIT.as_millis()
                ),
            );
        }
        let _ = self.stop.send(());
        if let Some(t) = self.status.take() {
            let _ = t.join();
        }
        let kept = self.link.lock().map(|mut l| l.take()).unwrap_or(None);
        match kept.map(Kept::stop) {
            Some(Some(stopped)) => match stopped {
                dlink::Stopped::StillRunning => log(
                    LOG_ERROR,
                    "dante-input error: the device did not end within the stop wait; its pump is left \
                     to end (the gate is closed, so it reaches OBS no more)",
                ),
                stopped => log(
                    LOG_INFO,
                    &format!("dante-input stop: device stopped ({stopped:?})"),
                ),
            },
            Some(None) => log(
                LOG_INFO,
                "dante-input stop: no device was running (the keeper was waiting); keeper stopped",
            ),
            None => log(LOG_INFO, "dante-input stop: no device was running"),
        }
    }
}

/// `take`: the status line's read, which starts the next window of the per-line maxima.
fn status_of(
    link: &Mutex<Option<Kept>>,
    feed: &Feed,
    tx: Option<&TxIn>,
    take: bool,
) -> Option<Status> {
    let guard = link.lock().ok()?;
    let mut st = guard
        .as_ref()?
        .with(|l| Status::read(l.media(), feed.delivered.load(Ordering::Relaxed)))?;
    st.obs_dropped = feed.dropped.load(Ordering::Relaxed);
    st.max_obs_us = feed.max_obs_ns.load(Ordering::Relaxed) / 1_000;
    st.stamp_jumps = feed.stamp_jumps.load(Ordering::Relaxed);
    st.gaps_unfilled = feed.gaps_unfilled.load(Ordering::Relaxed);
    st.min_lead_us = if take {
        feed.min_lead.take_us()
    } else {
        feed.min_lead.peek_us()
    };
    let mix = feed.mix_probe.read();
    st.late_to_mix = mix.short_ticks;
    st.mixed_late = mix.mixed_late;
    if let Some(t) = tx {
        st.tx(t.counts());
        (st.tx_late_pushes, st.tx_push_gap_max_us) = t.cadence(take);
    }
    Some(st)
}

/// The engine pump's identity (its stats' address), its running count of late wakes, its recent ones (oldest first; the count is read
/// first, so each counted wake is in them unless the ring dropped it) and its last whole minute's
/// latest wake, µs (obs#71); none before a device and its pump run.
fn pump_wakes(link: &Mutex<Option<Kept>>) -> (usize, u64, Vec<status::LateWake>, Option<u64>) {
    let Ok(guard) = link.lock() else {
        return (0, 0, Vec::new(), None);
    };
    guard
        .as_ref()
        .and_then(|k| k.with(pump_wakes_of))
        .unwrap_or((0, 0, Vec::new(), None))
}

fn pump_wakes_of(l: &Link) -> (usize, u64, Vec<status::LateWake>, Option<u64>) {
    let media = l.media();
    let (pump, total, recent) = media
        .engine_stats()
        .map(|s| {
            let wakes = s.wakes();
            let total = wakes.late_wakes();
            let recent = wakes
                .recent()
                .into_iter()
                .map(|w| status::LateWake {
                    unix_ms: w.unix_ms,
                    behind_us: w.behind_us,
                    rebootstrap: w.rebootstrap,
                })
                .collect();
            (Arc::as_ptr(&s) as usize, total, recent)
        })
        .unwrap_or_default();
    let minute = media.engine().and_then(|p| p.wake_behind_minute_max_us);
    (pump, total, recent, minute)
}

fn status_loop(
    link: &Mutex<Option<Kept>>,
    stopped: &mpsc::Receiver<()>,
    feed: &Feed,
    tx: Option<&TxIn>,
) {
    let mut ended_seen = None;
    let mut lines = 0u32;
    let mut wake_log = status::WakeLog::default();
    let mut minute_logged = Instant::now();
    let mut first_pull_logged = false;
    loop {
        match stopped.recv_timeout(status_wait(lines)) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => return,
        }
        // obs#138: the keeper's state: an end by itself (the keeper starts the device again
        // within 2 s, so the device is rarely seen ended), and the waits.
        let Some(k) = link.lock().ok().and_then(|g| g.as_ref().map(Kept::state)) else {
            return;
        };
        if let Some(l) = ended_line(&mut ended_seen, &k) {
            log(LOG_ERROR, &l);
        }
        let Some(st) = status_of(link, feed, tx, true) else {
            // No device runs: the keeper waits for the interface or retries a start. The status
            // line's start cadence (camera-box#1485) starts again with the next device.
            log(LOG_INFO, &kept_line(&k));
            lines = 0;
            continue;
        };
        log(LOG_INFO, &st.line());
        lines = lines.saturating_add(1);
        // obs#80: once, when the TX thread first pulls (its clock ready): the OBS frames that
        // came before it and were not written.
        if let Some(t) = tx
            && !first_pull_logged
            && t.pulled()
        {
            log(LOG_INFO, &status::first_pull_line(t.unpulled(), t.rate()));
            first_pull_logged = true;
        }
        // obs#71: each pump wake one block or more late, with its UTC time, so a soak's tone
        // break (and a box's dropout) can be set beside the pump's own lateness.
        let (pump, total, recent, minute) = pump_wakes(link);
        for l in &wake_log.lines(pump, total, &recent) {
            log(LOG_WARNING, l);
        }
        if minute_logged.elapsed() >= Duration::from_secs(60)
            && let Some(us) = minute
        {
            log(LOG_INFO, &status::minute_wake_line(us));
            minute_logged = Instant::now();
        }
    }
}

/// obs#138: the error line of an end by itself in the keeper's state (`the device ended: ...`),
/// once per end: `seen` holds the last one logged (the start count and its text).
pub fn ended_line(seen: &mut Option<(u64, String)>, k: &KeptState) -> Option<String> {
    let e = k.last_error.as_deref()?;
    if !e.starts_with("the device ended") {
        return None;
    }
    let now = (k.starts, e.to_owned());
    if seen.as_ref() == Some(&now) {
        return None;
    }
    *seen = Some(now);
    Some(format!(
        "dante-input error: the device ended by itself: {e} (the keeper starts it again)"
    ))
}

/// obs#138: the keeper's line while no device runs (the `dante-input status:` line needs one).
pub fn kept_line(k: &KeptState) -> String {
    let phase = match k.phase {
        Phase::Waiting => "waiting",
        Phase::Running => "running",
        Phase::Retrying => "retrying",
    };
    format!(
        "dante-input kept: phase={phase} starts={} looks={} last_error={}",
        k.starts,
        k.looks,
        k.last_error.as_deref().unwrap_or("none"),
    )
}

fn write_err(err: *mut c_char, len: usize, msg: &str) {
    if err.is_null() || len == 0 {
        return;
    }
    let bytes = msg.as_bytes();
    let n = bytes.len().min(len - 1);
    // SAFETY: the caller gives `len` writable bytes at `err`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), err.cast::<u8>(), n);
        *err.add(n) = 0;
    }
}

/// Starts the device of the config file at `path`. NULL on failure, the reason in `err`
/// (and logged as `dante-input error:`).
///
/// # Safety
/// `path` is a NUL-terminated string; `err` has `err_len` writable bytes or is NULL; `cb` and
/// `opaque` stay valid until dante_input_stop returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_start(
    path: *const c_char,
    obs_rate: u32,
    cb: AudioCb,
    opaque: *mut c_void,
    err: *mut c_char,
    err_len: usize,
) -> *mut DanteInput {
    if path.is_null() {
        write_err(err, err_len, "no config path");
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's contract.
    let path = unsafe { CStr::from_ptr(path) }
        .to_string_lossy()
        .into_owned();
    let started =
        std::panic::catch_unwind(|| DanteInput::start(Path::new(&path), obs_rate, cb, opaque));
    let msg = match started {
        Ok(Ok(d)) => return Box::into_raw(Box::new(d)),
        Ok(Err(why)) => why,
        Err(_) => "the device start panicked".to_string(),
    };
    log(LOG_ERROR, &format!("dante-input error: {msg}"));
    write_err(err, err_len, &msg);
    std::ptr::null_mut()
}

/// The device's sample rate, Hz: every block's.
///
/// # Safety
/// `d` comes from dante_input_start and was not stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_sample_rate(d: *const DanteInput) -> u32 {
    // SAFETY: the caller's contract.
    unsafe { d.as_ref() }.map_or(0, DanteInput::rate)
}

/// The RX channels the device hands over per block.
///
/// # Safety
/// `d` comes from dante_input_start and was not stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_channels(d: *const DanteInput) -> u32 {
    // SAFETY: the caller's contract.
    unsafe { d.as_ref() }.map_or(0, DanteInput::channels)
}

/// The OBS track (from 1) the device sends on its TX channels; 0 without TX (obs#41).
///
/// # Safety
/// `d` comes from dante_input_start and was not stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_tx_track(d: *const DanteInput) -> u32 {
    // SAFETY: the caller's contract.
    unsafe { d.as_ref() }.map_or(0, DanteInput::tx_track)
}

/// The rate, Hz, to hand dante_input_tx_push the track at; 0 without TX.
///
/// # Safety
/// `d` comes from dante_input_start and was not stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_tx_rate(d: *const DanteInput) -> u32 {
    // SAFETY: the caller's contract.
    unsafe { d.as_ref() }.map_or(0, DanteInput::tx_rate)
}

/// Hands the TX `frames` frames of OBS's track as `channels` float planes (left, right; one plane
/// goes out on both). Call it from OBS's audio thread only, at dante_input_tx_rate.
///
/// # Safety
/// `d` comes from dante_input_start and was not stopped; `planes` holds `channels` pointers, each
/// to `frames` floats, or is NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_tx_push(
    d: *const DanteInput,
    planes: *const *const f32,
    channels: u32,
    frames: u32,
) {
    // SAFETY: the caller's contract.
    let Some(d) = (unsafe { d.as_ref() }) else {
        return;
    };
    if planes.is_null() || channels == 0 {
        return;
    }
    let frames = frames as usize;
    let n = (channels as usize).min(config::TX_CHANNELS);
    let mut views: [&[f32]; config::TX_CHANNELS] = [&[]; config::TX_CHANNELS];
    for (c, view) in views.iter_mut().enumerate().take(n) {
        // SAFETY: the caller's contract: `channels` plane pointers.
        let p = unsafe { *planes.add(c) };
        if p.is_null() {
            return;
        }
        // SAFETY: the caller's contract: each plane holds `frames` floats.
        *view = unsafe { std::slice::from_raw_parts(p, frames) };
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        d.tx_push(&views[..n], frames)
    }));
}

/// obs#94 (camera-box#1527): hands the device the OBS mix's counts for its status line's
/// late_to_mix and mixed_late; a NULL `cb` clears it. The device's status thread calls
/// `cb(opaque, &short_ticks, &mixed_late)` once a status line, and `cb` writes both counts.
///
/// # Safety
/// `d` comes from dante_input_start and was not stopped; `cb` and `opaque` stay valid until
/// dante_input_stop returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_set_mix_probe(
    d: *const DanteInput,
    cb: Option<MixProbeCb>,
    opaque: *mut c_void,
) {
    // SAFETY: the caller's contract.
    if let Some(d) = unsafe { d.as_ref() } {
        d.set_mix_probe(cb.map(|cb| (cb, opaque)));
    }
}

/// Stops the device; no callback runs after this returns.
///
/// # Safety
/// `d` comes from dante_input_start, once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dante_input_stop(d: *mut DanteInput) {
    if d.is_null() {
        return;
    }
    // SAFETY: the caller's contract.
    let d = unsafe { Box::from_raw(d) };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.stop())).is_err() {
        log(LOG_ERROR, "dante-input error: the device stop panicked");
    }
}

#[cfg(test)]
mod tests;
