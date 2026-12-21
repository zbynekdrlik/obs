//! obs#163, owner decision 21.12.2026 (camera-box#1637): the priorities of OBS's threads on the
//! strih boxes are frozen at v0.4.90's state. v0.4.91-v0.4.94 raised the JPEG XS inputs, the
//! graphics thread, the Dante device and the program's encoder to nice -5 one after the other; each
//! step only chose which side lost its frames, and the program sender's stalls began with them.
//! A new priority is no fix for a loss: the fix is less work.
//!
//! v0.4.90's one setting stays: `send_nice`, which the vstack library applies to its own `jxs-send`.
//! The render tick's pin (issue 1357) stays too: it covers the sleep before a tick, not the work.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every C, C++ and Rust source under `dir`.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("obs#163: read {dir:?}: {e}")) {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                sources(&path, out);
            }
        } else if path
            .extension()
            .is_some_and(|e| ["c", "h", "cpp", "hpp", "rs"].iter().any(|x| e == *x))
            || path.file_name().is_some_and(|n| n == "Cargo.toml")
        {
            out.push(path);
        }
    }
}

/// The render tick's pin (issue 1357, in v0.4.90) is the one file that may switch a scheduler class.
const RENDER_TICK_PIN: &str = "obs-genlock-render-tick-pin.h";

/// `text` without its comments, line by line: a `//` line, the lines of an open `/* */` block, and a
/// `#` line in a Cargo.toml. The text after a block's closing `*/` is kept as code, and a `*` line
/// counts as comment only while a block is open, so a wrapped `* x` product stays code. Strings and
/// nested Rust comments are not parsed: a `/*` after code on a line opens nothing here, so its
/// comment lines are read as code and a name in them fails the test loudly. The one way left to
/// hide code is a line starting `/*` inside a multi-line string; when no `*/` follows it, the block
/// is still open at the end of the file, which is returned as `true` and reported as a hit.
fn code_only(text: &str, is_cargo_toml: bool) -> (String, bool) {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let l = line.trim_start();
        if is_cargo_toml {
            if !l.starts_with('#') {
                out.push(line);
            }
        } else if in_block {
            if let Some(end) = l.find("*/") {
                in_block = false;
                out.push(&l[end + 2..]);
            }
        } else if l.starts_with("//") {
        } else if let Some(rest) = l.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => out.push(&rest[end + 2..]),
                None => in_block = true,
            }
        } else {
            out.push(line);
        }
    }
    (out.join("\n"), in_block)
}

/// Each call in a source's `text` that changes a thread's nice or scheduling.
fn priority_calls(text: &str, is_render_tick_pin: bool) -> Vec<&'static str> {
    let (code, unclosed) = code_only(text, false);
    let mut hits: Vec<&'static str> = [
        "setpriority(",
        "SYS_setpriority",
        "__NR_setpriority",
        "sched_setattr",
        "sched_setparam",
        "pthread_setschedparam",
        "pthread_setschedprio",
        "pthread_attr_setschedparam",
        "pthread_attr_setschedpolicy",
        "SetThreadPriority",
        "thread_priority::",
    ]
    .into_iter()
    .filter(|call| code.contains(call))
    .collect();
    if !is_render_tick_pin && code.contains("sched_setscheduler") {
        hits.push("sched_setscheduler");
    }
    // `nice(` as a call of libc's: not the end of a longer name (`send_nice(`), not a method
    // (`.nice(`, `->nice(`), not a definition (`fn nice(`)
    let bare_nice = code.match_indices("nice(").any(|(at, _)| {
        let before = &code[..at];
        before
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '>'))
            && !before.ends_with("fn ")
    });
    if bare_nice {
        hits.push("nice(");
    }
    if unclosed {
        hits.push("a /* block left open to the end, which may hide code");
    }
    hits
}

/// A Cargo.toml that depends on a thread-priority crate: as a key (`thread-priority = ...`, quoted
/// or not), as a table (`[dependencies.thread-priority]`), or renamed (`package = "thread-priority"`).
fn priority_crate(cargo_toml: &str) -> bool {
    code_only(cargo_toml, true).0.lines().any(|line| {
        let l: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        l.trim_start_matches(['"', '\''])
            .starts_with("thread-priority")
            || l.contains(".thread-priority]")
            || l.contains(".\"thread-priority\"]")
            || l.contains(".'thread-priority']")
            || l.contains("package=\"thread-priority\"")
            || l.contains("package='thread-priority'")
    })
}

#[test]
fn the_check_sees_each_way_of_setting_a_priority() {
    for call in [
        "setpriority(PRIO_PROCESS, 0, -5);",
        "syscall(SYS_setpriority, 0, 0, -5);",
        "syscall(__NR_setpriority, 0, 0, -5);",
        "sched_setattr(0, &attr, 0);",
        "sched_setparam(0, &p);",
        "pthread_setschedparam(t, SCHED_FIFO, &p);",
        "pthread_setschedprio(t, 5);",
        "pthread_attr_setschedparam(&a, &p);",
        "pthread_attr_setschedpolicy(&a, SCHED_RR);",
        "SetThreadPriority(h, THREAD_PRIORITY_HIGHEST);",
        "sched_setscheduler(0, SCHED_FIFO, &p);",
        "thread_priority::set_current_thread_priority(p)",
        "nice(-5);",
        "nice(2);",
        "libc::nice(-5);",
        "x = 1; /* a note */ nice(1);",
        "p = \"/*.*\"; setpriority(PRIO_PROCESS, 0, -5);",
        "u(\"http://x\"); nice(-5);",
        "/* a note */ setpriority(PRIO_PROCESS, 0, -5);",
        "let x = a\n    * libc::nice(-5);",
        "int y = 2\n\t* pthread_setschedprio(t, 5);",
        "/* old note\n */ setpriority(PRIO_PROCESS, 0, -5);",
        "/* a */ setpriority(PRIO_PROCESS, 0, -5); /* b */",
        "let s = \"a\n/* not a comment\n\";\nlibc::nice(-5);",
    ] {
        assert!(
            !priority_calls(call, false).is_empty(),
            "obs#163: the check misses {call}"
        );
    }
    for not_a_call in [
        "cfg.send_nice = o->send_nice; set_send_nice(s, 1);",
        "o.nice(3); p->nice(3); fn nice(x: i32) {}",
        "// see nice(2) and setpriority(2); the thread-priority freeze\n",
        "/* pthread_setschedparam(3), SetThreadPriority */",
        "/*\n * sched_setattr and nice(2), the man pages\n */",
    ] {
        assert!(
            priority_calls(not_a_call, false).is_empty(),
            "obs#163: the check reports {not_a_call}"
        );
    }
    assert!(priority_calls("sched_setscheduler(0, SCHED_FIFO, &p);", true).is_empty());
    assert!(priority_crate("[dependencies]\nthread-priority = \"1\"\n"));
    assert!(priority_crate(
        "[dependencies]\nprio = { package = \"thread-priority\", version = \"1\" }\n"
    ));
    assert!(priority_crate(
        "[dependencies.thread-priority]\nversion = \"1\"\n"
    ));
    assert!(priority_crate(
        "[dependencies]\n\"thread-priority\" = \"1\"\n"
    ));
    assert!(priority_crate(
        "[dependencies.\"thread-priority\"]\nversion = \"1\"\n"
    ));
    assert!(priority_crate(
        "[dependencies]\nx = { git = \"https://e/x#r\", package=\"thread-priority\" }\n"
    ));
    assert!(!priority_crate(
        "[dependencies]\n# no thread-priority crate here\nlibc = \"0.2\"\n"
    ));
}

#[test]
fn no_obs_thread_sets_a_nice() {
    let mut files = Vec::new();
    for dir in [
        "vendor/obs-studio/libobs",
        "vendor/distroav/src",
        "plugins/dante-input",
    ] {
        sources(&root().join(dir), &mut files);
    }
    assert!(
        files.len() > 200,
        "obs#163: only {} sources read",
        files.len()
    );
    let found: Vec<String> = files
        .iter()
        .filter_map(|f| {
            let text = String::from_utf8_lossy(&fs::read(f).expect("read a source")).into_owned();
            let hits = if f.ends_with("Cargo.toml") {
                if priority_crate(&text) {
                    vec!["the thread-priority crate"]
                } else {
                    Vec::new()
                }
            } else {
                priority_calls(&text, f.ends_with(RENDER_TICK_PIN))
            };
            (!hits.is_empty()).then(|| format!("{} ({})", f.display(), hits.join(", ")))
        })
        .collect();
    let pin = fs::read_to_string(
        root()
            .join("vendor/obs-studio/libobs")
            .join(RENDER_TICK_PIN),
    )
    .expect("read the render tick's pin");
    assert_eq!(
        code_only(&pin, false).0.matches("sched_setscheduler(").count(),
        3,
        "obs#163: the render tick's pin switches the scheduler class in its three v0.4.90 places only"
    );
    assert!(
        found.is_empty(),
        "obs#163: the thread priorities are frozen at v0.4.90's (owner, camera-box#1637), but these set a priority: {found:?}"
    );
}

#[test]
fn the_nice_settings_of_v0_4_91_to_94_are_gone_and_send_nice_stays() {
    let read = |rel: &str| {
        fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#163: read {rel}: {e}"))
    };
    for (file, key) in [
        ("vendor/distroav/src/jxs-source.cpp", "jxs_nice"),
        ("vendor/distroav/src/jxs-output.cpp", "encoder_nice"),
        ("plugins/dante-input/ffi/src/config.rs", "thread_nice"),
        (
            "plugins/dante-input/dante-input.example.toml",
            "thread_nice",
        ),
    ] {
        assert!(!read(file).contains(key), "obs#163: {file} still has {key}");
    }
    let output = read("vendor/distroav/src/jxs-output.cpp");
    assert!(
        output.contains("cfg.send_nice = o->send_nice;")
            && output.contains("obs_data_set_default_int(settings, PROP_SEND_NICE, 0);"),
        "obs#163: send_nice (v0.4.90) must still reach the sender, 0 unless set"
    );
}
