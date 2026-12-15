//! obs#151: the shipped binary end to end. `obs-rig serve` on a real port, plain HTTP over TCP,
//! a recording fake of `systemctl --user` (an external tool), then SIGTERM (what systemd sends) for a clean stop.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn http(port: u16, method: &str, path: &str, body: &str) -> Option<(u16, String)> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: x\r\nUser-Agent: serve-binary-test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let code = out.split(' ').nth(1)?.parse().ok()?;
    let body = out.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    Some((code, body))
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

#[test]
fn serve_answers_the_contract_and_stops_on_sigint() {
    let dir = tempfile::tempdir().unwrap();
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-systemctl.sh");
    let systemctl = dir.path().join("systemctl");
    std::fs::write(
        &systemctl,
        format!(
            "#!/bin/bash\nset -euo pipefail\nFAKE_DIR='{}' exec bash '{}' \"$@\"\n",
            sq(&dir.path().display().to_string()),
            sq(&fake.display().to_string())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("active"), "active\n").unwrap();
    let state = dir.path().join("obs-rig.json");
    // Off before the start: the service must stop the running OBS unit at once.
    obs_rig::state::write(&state, obs_rig::State::Off).unwrap();

    let port = free_port();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_obs-rig"))
            .args(["serve", "--listen", &format!("127.0.0.1:{port}")])
            .args(["--unit", "strih-obs.service", "--state-file"])
            .arg(&state)
            .args([
                "--machine-name",
                "stream-pp",
                "--machine-address",
                "192.168.10.5",
            ])
            .arg("--systemctl")
            .arg(&systemctl)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    // The API answers at once; the start check (the first reconcile) stops OBS right after.
    let status = loop {
        if let Some(r) = http(port, "GET", "/api/status", "") {
            if r.1.contains("\"active\":\"inactive\"") {
                break r;
            }
        }
        assert!(
            Instant::now() < deadline,
            "obs-rig serve never answered with OBS stopped"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.0, 200);
    let s: serde_json::Value = serde_json::from_str(&status.1).unwrap();
    assert_eq!(s["contract"], 2);
    assert_eq!(s["machine"]["name"], "stream-pp");
    assert_eq!(s["state"], "off");
    assert_eq!(
        s["obs"]["active"], "inactive",
        "the start check did not stop OBS: {s}"
    );
    assert_eq!(s["health"], "ok");

    let (code, body) = http(port, "PUT", "/api/state", r#"{"state":"on"}"#).unwrap();
    assert_eq!(code, 202, "{body}");
    let s: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s["state"], "on");
    assert_eq!(s["obs"]["active"], "active");

    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    let changes: Vec<&str> = calls
        .lines()
        .filter(|l| !l.starts_with("is-active"))
        .collect();
    assert_eq!(
        changes,
        ["stop strih-obs.service", "start strih-obs.service"]
    );

    let pid = server.0.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let deadline = Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(st) = server.0.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < deadline,
            "obs-rig serve did not stop on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(exit.success(), "{exit}");
    let mut log = String::new();
    server
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    assert!(log.contains("state off, unit was active: stopped"), "{log}");
    assert!(log.contains("state change applied"), "{log}");
    assert!(log.contains("SIGTERM: stopping"), "{log}");
    assert!(
        log.contains("serve-binary-test"),
        "the caller is not logged: {log}"
    );
    assert!(
        !log.contains('\u{1b}'),
        "colour codes in a non-terminal log: {log:?}"
    );
}

#[test]
fn serve_refuses_an_empty_token_file_and_a_taken_port() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "\n").unwrap();
    let st = dir.path().join("s.json");
    let out = Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .args([
            "serve",
            "--listen",
            "127.0.0.1:1",
            "--unit",
            "x.service",
            "--state-file",
        ])
        .arg(&st)
        .arg("--token-file")
        .arg(&token)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("is empty"));

    let missing = Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .args([
            "serve",
            "--listen",
            "127.0.0.1:1",
            "--unit",
            "x.service",
            "--state-file",
        ])
        .arg(&st)
        .arg("--token-file")
        .arg(dir.path().join("nope"))
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));

    // An address without a name must not be dropped silently in favour of the identity file.
    let lone = Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .args([
            "serve",
            "--listen",
            "127.0.0.1:1",
            "--unit",
            "x.service",
            "--state-file",
        ])
        .arg(&st)
        .args(["--machine-address", "10.0.0.5"])
        .output()
        .unwrap();
    assert_eq!(lone.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&lone.stderr).contains("--machine-name"));

    // A taken port with the state off and OBS running: serve still stops OBS, then exits 1.
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-systemctl.sh");
    let systemctl = dir.path().join("systemctl");
    std::fs::write(
        &systemctl,
        format!(
            "#!/bin/bash\nset -euo pipefail\nFAKE_DIR='{}' exec bash '{}' \"$@\"\n",
            sq(&dir.path().display().to_string()),
            sq(&fake.display().to_string())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("active"), "active\n").unwrap();
    obs_rig::state::write(&st, obs_rig::State::Off).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let out = Command::new(env!("CARGO_BIN_EXE_obs-rig"))
        .args(["serve", "--listen", &format!("127.0.0.1:{port}")])
        .args(["--unit", "x.service", "--state-file"])
        .arg(&st)
        .arg("--systemctl")
        .arg(&systemctl)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(log.contains("cannot listen"), "{log}");
    assert!(
        log.contains("reconcile before exit: state off, unit was active: stopped"),
        "{log}"
    );
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.lines().any(|l| l == "stop x.service"), "{calls}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("active"))
            .unwrap()
            .trim(),
        "inactive"
    );
}

/// A path inside a single-quoted shell word: each `'` closes, escapes and reopens the quote.
fn sq(s: &str) -> String {
    s.replace('\'', "'\\''")
}
