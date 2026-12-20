//! The real device on a real interface: start, the device's sockets bound on the config's ports,
//! the status line, stop and the ports free again. Run by CI on a dummy interface it creates
//! (sudo); the interface comes from DANTE_INPUT_TEST_IFACE and the test fails without one.
//!
//! Scope: the device's life, not audio. There is no Dante transmitter on the dummy interface, so
//! nothing here can prove RX audio or loss; camera-box's E2E program-audio gate on strih-snv
//! does, from the `dante-input status:` line (obs#1).

use std::ffi::c_void;
use std::net::UdpSocket;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dante_input_ffi::DanteInput;

/// One device at a time: the tests share the process (and its PTP follower).
static ONE_DEVICE: Mutex<()> = Mutex::new(());

unsafe extern "C" fn drop_audio(_: *mut c_void, _: *const *const f32, _: u32, _: u32, _: u64) {}

/// obs#138: the device starts through dlink's keeper, on its own thread, so `start` returns before
/// the device may run. Waits (at most 10 s) until it does, its status readable.
fn running(d: &DanteInput) {
    let until = Instant::now() + Duration::from_secs(10);
    while d.status().is_none() {
        assert!(
            Instant::now() < until,
            "the kept device did not run within 10 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn iface_ip() -> (String, String) {
    let iface = std::env::var("DANTE_INPUT_TEST_IFACE")
        .expect("DANTE_INPUT_TEST_IFACE names the interface this test runs the device on");
    let ip = std::env::var("DANTE_INPUT_TEST_IP")
        .expect("DANTE_INPUT_TEST_IP is that interface's IPv4 address");
    (iface, ip)
}

#[test]
fn the_device_starts_on_its_ports_reports_status_and_frees_them_on_stop() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let (iface, ip) = iface_ip();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dante-input.toml");
    // Every port sits below Linux's ephemeral range (32768-60999). RX flow ports go up from
    // rx_port_base; 47200 put them where any outbound socket on the CI runner can hold one
    // (v0.4.7 tag run: "RX flow port 47214: Address already in use"). The ARC port 24440 is no
    // device slot's (4440-4471), so both flow bases are set, inside the dstack flow range
    // 29800-31847 (dlink v0.6.118, dstack #264).
    std::fs::write(
        &path,
        format!(
            "name = \"obs-e2e\"\niface = \"{iface}\"\nrx = [\"Master L\", \"Master R\"]\n\
             network_rate = 96000\narc_port = 24440\ncmc_port = 28800\nflows_port = 24455\nrx_port_base = 31000\ntx_port_base = 31032\n\
             [[subscribe]]\nrx = 1\ntx_channel = \"L\"\ntx_device = \"nobody\"\n"
        ),
    )
    .unwrap();
    // OBS at 48 kHz on a 96 kHz network: dlink's 2:1 step.
    let d = DanteInput::start(&path, 48_000, drop_audio, std::ptr::null_mut())
        .expect("the device starts");
    running(&d);
    assert_eq!(d.channels(), 2);
    assert_eq!(d.rate(), 48_000);
    for port in [24440, 28800, 24455, 31000, 31032] {
        assert!(
            UdpSocket::bind((ip.as_str(), port)).is_err(),
            "UDP {ip}:{port} should be the device's while it runs"
        );
    }
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(d.ended(), None, "the device ended by itself");
    let line = d.status().expect("a running device has a status").line();
    eprintln!("{line}");
    assert!(line.starts_with("dante-input status: clock="), "{line}");
    for field in [
        " rx_packets=",
        " rx_loss=",
        " underruns=",
        " rx_holes=",
        " late_blocks=",
        " max_process_us=",
        " obs_dropped=",
        " max_obs_us=",
        " delivered_frames=",
        // camera-box#1510 (dstack #234): appended after max_obs_us.
        " wire_late=",
        " wake_delay_us=",
        " wake_delay_peak_us=",
        // obs#41: the TX tokens, 0 on a device without TX.
        " tx_track=0 tx_played=0 tx_underruns=0 tx_recentres=0 tx_overflows=0 tx_ppm=0.0 tx_priming=0",
    ] {
        assert!(line.contains(field), "{field} missing: {line}");
    }
    // obs#45 (dstack #278): reorders apart from loss; obs#47 (dstack v0.6.126): the start
    // burst apart from the holes; obs#56 (dlink v0.6.136): the TX resyncs, the last token. All
    // counts.
    // obs#57 (dlink v0.6.137): the gate's counters, each a count; obs#56: the TX writer's
    // cadence after them, last (0 without TX).
    // obs#94: the hand-off lead, the mix's sat-out ticks and its MIXED_LATE re-anchors, last.
    let (line_head, mixed) = line
        .rsplit_once(" mixed_late=")
        .unwrap_or_else(|| panic!("mixed_late missing at the end: {line}"));
    assert!(
        mixed.parse::<u64>().is_ok(),
        "mixed_late is a count: {line}"
    );
    let (rest, late) = line_head
        .rsplit_once(" late_to_mix=")
        .unwrap_or_else(|| panic!("late_to_mix missing at the end: {line}"));
    assert!(
        late.parse::<u64>().is_ok(),
        "late_to_mix is a count: {line}"
    );
    let (rest, lead) = rest
        .rsplit_once(" min_lead_us=")
        .unwrap_or_else(|| panic!("min_lead_us missing before late_to_mix: {line}"));
    assert!(
        lead == "none" || lead.parse::<i64>().is_ok(),
        "min_lead_us is none or signed µs: {line}"
    );
    let mut rest = rest;
    for key in [
        "tx_push_gap_max_us",
        "tx_late_pushes",
        "gaps_unfilled",
        "stamp_jumps",
        "play_at_max_dev_us",
        "play_at_steps",
    ] {
        let (head, v) = rest
            .rsplit_once(&format!(" {key}="))
            .unwrap_or_else(|| panic!("{key} missing at the end: {line}"));
        assert!(v.parse::<u64>().is_ok(), "{key} is a count: {line}");
        rest = head;
    }
    let (rest, resyncs) = rest
        .rsplit_once(" tx_resyncs=")
        .unwrap_or_else(|| panic!("tx_resyncs missing: {line}"));
    assert!(
        resyncs.parse::<u64>().is_ok(),
        "tx_resyncs comes before the gate's counters, a count: {line}"
    );
    let (head, start_holes) = rest
        .rsplit_once(" start_holes=")
        .unwrap_or_else(|| panic!("start_holes missing before tx_resyncs: {line}"));
    assert!(
        start_holes.parse::<u64>().is_ok(),
        "start_holes comes right before tx_resyncs, a count: {line}"
    );
    let reordered = head
        .rsplit_once(" rx_reordered=")
        .map(|(_, v)| v)
        .unwrap_or_else(|| panic!("rx_reordered missing before start_holes: {line}"));
    assert!(
        reordered.parse::<u64>().is_ok(),
        "rx_reordered comes right before start_holes, a count: {line}"
    );
    // dtray's obs part: dlink calls the hook on its own thread, so the first reads may not
    // carry it yet.
    let mut app = serde_json::Value::Null;
    for _ in 0..40 {
        let v: serde_json::Value =
            serde_json::from_str(&d.device_status().expect("a running device has a status"))
                .expect("dlink's status is JSON");
        app = v["app"].clone();
        if app.is_object() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("app: {app}");
    let state = app["state"].as_str().unwrap_or_default();
    assert!(state == "ok" || state == "warn", "app: {app}");
    assert!(
        app["line"]
            .as_str()
            .unwrap_or_default()
            .starts_with("OBS: "),
        "app: {app}"
    );
    d.stop();
    for port in [24440, 28800, 24455, 31000, 31032] {
        UdpSocket::bind((ip.as_str(), port))
            .unwrap_or_else(|e| panic!("UDP {ip}:{port} still held after stop: {e}"));
    }
}

/// obs#41 (camera-box#1513): a device with `tx` takes OBS's track as OBS hands it (1024 frames
/// every 1024 frames' time, on OBS's own clock), primes its FIFO and plays it into the TX
/// channels; the status line's tx_* tokens show it. The wire itself is dlink's (dstack's tests).
///
/// obs#76: the TX thread pulls the track (dlink's TX pull) only on a ready media clock, as it
/// sends only then; with no grandmaster the pump free-paces and nothing is pulled. So the device
/// runs on the test clock (`test_clock_ppm`, the soak's): a ready media clock with no PTP. It needs
/// DANTE_INPUT_TEST_CLOCK=1 in the environment (CI sets it; without it the config refuses
/// `test_clock_ppm` and the start fails, the reason in the log).
#[test]
fn a_device_with_tx_plays_obs_s_track_into_its_tx_channels() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let (iface, _ip) = iface_ip();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dante-input.toml");
    std::fs::write(
        &path,
        format!(
            "name = \"obs-e2e-tx\"\niface = \"{iface}\"\nrx = [\"Master L\", \"Master R\"]\n\
             tx = [\"OBS program L\", \"OBS program R\"]\n\
             network_rate = 96000\ntest_clock_ppm = 0.0\narc_port = 24441\ncmc_port = 28801\nflows_port = 24456\nrx_port_base = 31100\ntx_port_base = 31132\n"
        ),
    )
    .unwrap();
    let d = DanteInput::start(&path, 48_000, drop_audio, std::ptr::null_mut())
        .expect("the device with TX starts");
    running(&d);
    assert_eq!(d.tx_track(), 1);
    assert_eq!(d.tx_rate(), 48_000);
    let left = vec![0.25f32; 1024];
    let right = vec![-0.25f32; 1024];
    let start = Instant::now();
    let mut sent = 0u64;
    while start.elapsed() < Duration::from_secs(3) {
        // OBS's pace: 1024 frames at 48 kHz every 21.33 ms.
        let due = start.elapsed().as_secs_f64() * 48_000.0;
        while (sent as f64) < due {
            d.tx_push(&[&left, &right], 1024);
            sent += 1024;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(d.ended(), None, "the device ended by itself");
    let st = d.status().expect("a running device has a status");
    let line = st.line();
    eprintln!("{line}");
    assert!(
        line.starts_with("dante-input status: clock=media "),
        "{line}"
    );
    assert_eq!(st.tx_track, 1, "{line}");
    assert!(
        !st.tx_priming,
        "the player primed on the pushed track: {line}"
    );
    // ~3 s of pump blocks at 48 kHz, less the start: well past 1 s of frames played.
    assert!(st.tx_played > 48_000, "{line}");
    assert_eq!(st.tx_overflows, 0, "{line}");
    assert!(line.contains(" tx_track=1 tx_played="), "{line}");
    // dlink's view of the TX pull (dstack#363): the TX thread filled the blocks itself.
    let v: serde_json::Value =
        serde_json::from_str(&d.device_status().expect("a running device has a status"))
            .expect("dlink's status is JSON");
    eprintln!("device status: {v}");
    let blocks = tx_pull_blocks(&v);
    assert!(blocks > 0, "the TX thread filled no block: {v}");
    d.stop();
}

/// The TX pull's `blocks` anywhere in dlink's status JSON (dstack#363 `tx_pull`).
fn tx_pull_blocks(v: &serde_json::Value) -> u64 {
    match v {
        serde_json::Value::Object(m) => m
            .get("tx_pull")
            .and_then(|p| p["blocks"].as_u64())
            .unwrap_or_else(|| m.values().map(tx_pull_blocks).max().unwrap_or(0)),
        serde_json::Value::Array(a) => a.iter().map(tx_pull_blocks).max().unwrap_or(0),
        _ => 0,
    }
}

/// obs#76 (dstack's contract): the TX thread fills OBS's track only while its media clock is ready;
/// with no grandmaster and no test clock the pump free-paces, nothing is sent, and the TX pull
/// stays idle; OBS's frames are not written before the first pull and count no overflow (obs#80).
#[test]
fn on_a_free_clock_the_tx_pull_stays_idle() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let (iface, _ip) = iface_ip();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dante-input.toml");
    std::fs::write(
        &path,
        format!(
            "name = \"obs-e2e-free\"\niface = \"{iface}\"\nrx = [\"Master L\", \"Master R\"]\n\
             tx = [\"OBS program L\", \"OBS program R\"]\n\
             network_rate = 96000\narc_port = 24441\ncmc_port = 28801\nflows_port = 24456\nrx_port_base = 31100\ntx_port_base = 31132\n"
        ),
    )
    .unwrap();
    let d = DanteInput::start(&path, 48_000, drop_audio, std::ptr::null_mut())
        .expect("the device with TX starts");
    running(&d);
    let left = vec![0.25f32; 1024];
    let right = vec![-0.25f32; 1024];
    let start = Instant::now();
    let mut sent = 0u64;
    while start.elapsed() < Duration::from_secs(2) {
        let due = start.elapsed().as_secs_f64() * 48_000.0;
        while (sent as f64) < due {
            d.tx_push(&[&left, &right], 1024);
            sent += 1024;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let st = d.status().expect("a running device has a status");
    let line = st.line();
    let v: serde_json::Value =
        serde_json::from_str(&d.device_status().expect("a running device has a status"))
            .expect("dlink's status is JSON");
    eprintln!("{line}");
    eprintln!("device status: {v}");
    assert!(
        line.starts_with("dante-input status: clock=free "),
        "{line}"
    );
    assert_eq!(st.tx_played, 0, "{line}");
    assert!(st.tx_priming, "{line}");
    // obs#80: a device waiting for its clock is not dropping OBS frames.
    assert_eq!(st.tx_overflows, 0, "{line}");
    assert_eq!(tx_pull_blocks(&v), 0, "{v}");
    d.stop();
}

/// This process's thread ids (`/proc/self/task`).
fn tids() -> std::collections::HashSet<std::ffi::OsString> {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .map(|t| t.file_name())
        .collect()
}

/// The nice of each of this process's threads named `name` (`/proc/self/task/*/stat`, field 19)
/// that is not in `old`: a device another test left running keeps its own threads.
fn nice_of(name: &str, old: &std::collections::HashSet<std::ffi::OsString>) -> Vec<i64> {
    let mut nices = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        if old.contains(&task.file_name()) {
            continue;
        }
        let Ok(comm) = std::fs::read_to_string(task.path().join("comm")) else {
            continue;
        };
        if comm.trim_end() != name {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(task.path().join("stat")) else {
            continue;
        };
        let (_, after) = stat
            .rsplit_once(')')
            .expect("a stat line names its comm in ()");
        // Field 3 (the state) is the first after the comm, so field 19 (nice) is the 17th.
        let nice = after
            .split_whitespace()
            .nth(16)
            .expect("a stat line has a nice");
        nices.push(nice.parse().expect("the nice is a number"));
    }
    nices
}

/// obs#163: v0.4.92 left dlink's pump at nice 0 under OBS's JPEG XS and graphics threads at -5,
/// and strih-snv lost program audio twice. The device's threads run at `thread_nice`: the keeper,
/// the threads dlink starts on it (the pump `dstack-engine`, `dstack-rx`) and the feeder. The
/// status thread and the thread that started the device keep theirs. A raised nice (3) needs no
/// privilege, so CI's runner can set it.
#[test]
fn the_device_threads_run_at_its_thread_nice() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let (iface, _) = iface_ip();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dante-input.toml");
    std::fs::write(
        &path,
        format!(
            "name = \"obs-nice\"\niface = \"{iface}\"\nrx = [\"Master L\", \"Master R\"]\n\
             network_rate = 96000\narc_port = 24440\ncmc_port = 28800\nflows_port = 24455\nrx_port_base = 31000\ntx_port_base = 31032\n\
             thread_nice = 3\n"
        ),
    )
    .unwrap();
    let before = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let old = tids();
    let d = DanteInput::start(&path, 48_000, drop_audio, std::ptr::null_mut())
        .expect("the device starts");
    running(&d);
    // `dstack-rx` starts on dlink's device thread and the feeder sets its own nice after `start`
    // returns, so `running` does not wait for them: wait for each, at most 10 s.
    let until = Instant::now() + Duration::from_secs(10);
    for name in [
        "dlink-kept",
        "dstack-engine",
        "dstack-rx",
        "dante-input-obs",
    ] {
        loop {
            let nices = nice_of(name, &old);
            if !nices.is_empty() && nices.iter().all(|&n| n == 3) {
                break;
            }
            assert!(
                Instant::now() < until,
                "{name}: nice {nices:?} after 10 s, not 3"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let status = nice_of("dante-input-sta", &old);
    assert!(
        !status.is_empty() && status.iter().all(|&n| n == i64::from(before)),
        "the status thread keeps the starter's nice {before}: {status:?}"
    );
    assert_eq!(
        unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) },
        before,
        "the thread that started the device keeps its nice"
    );
    assert_eq!(d.ended(), None, "the device ended by itself");
    d.stop();
}

/// obs#138 (dstack#537, camera-box#1569): a venue powers up, OBS starts before the Dante VLAN's
/// DHCP lease. The source must register and the device wait for its interface (dlink::Kept), never
/// fail the start: before, `start` returned "no such interface, or it has no IPv4 address" and the
/// device stayed down until OBS was restarted by hand.
#[test]
fn a_device_whose_interface_is_not_there_yet_starts_waiting_and_stops_at_once() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dante-input.toml");
    std::fs::write(
        &path,
        "name = \"obs-wait\"\niface = \"nosuch138\"\nrx = [\"Master L\", \"Master R\"]\n\
         network_rate = 96000\narc_port = 24440\ncmc_port = 28800\nflows_port = 24455\nrx_port_base = 31000\ntx_port_base = 31032\n",
    )
    .unwrap();
    let d = DanteInput::start(&path, 48_000, drop_audio, std::ptr::null_mut())
        .expect("the start waits for the interface instead of failing");
    assert_eq!(d.channels(), 2);
    assert_eq!(d.rate(), 48_000);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        d.status().is_none(),
        "no device runs while its interface is not there"
    );
    assert!(d.device_status().is_none(), "no dlink status while waiting");
    assert_eq!(d.ended(), None, "a waiting device has not ended");
    let t = Instant::now();
    d.stop();
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "the stop ends the wait at once ({:?})",
        t.elapsed()
    );
}
