//! obs#163: the stall probe wrote about 19 lines a second on strih-snv (22.12.2026): every graphics
//! iteration of a loaded box is over the 20 ms bar, and the 20 lines/s cap then hid the rare ones.
//!
//! Now a record gets its own line only when it is loud: a lagged graphics tick, or a stall of at
//! least twice the bar. The rest is one summary per 5 s: the count of each kind, then the worst
//! record of each kind that got no line of its own, in the old line format. A loud record the
//! 20 lines/s cap dropped is one of those.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const LIBOBS: &str = "vendor/obs-studio/libobs";

const HARNESS: &str = r#"
#include "obs-stall-probe-core.h"

#define MS 1000000ULL
#define BAR (20 * MS)
#define CHECK(c) do { if (!(c)) { fprintf(stderr, "line %d: %s\n", __LINE__, #c); return 1; } } while (0)

static struct sp_record rec(uint32_t kind, uint64_t start_ms, uint64_t wall_ms)
{
	struct sp_record r;
	memset(&r, 0, sizeof(r));
	r.kind = kind;
	r.start_ns = start_ms * MS;
	r.end_ns = (start_ms + wall_ms) * MS;
	return r;
}

int main(void)
{
	/* a graphics iteration's stall is its work, without the planned sleep */
	struct sp_record g = rec(SP_KIND_GRAPHICS, 100, 33);
	g.phase_ns[SP_GR_SLEEP] = 9 * MS;
	CHECK(sp_stall_ns(&g) == 24 * MS);
	CHECK(!sp_loud(&g, BAR));
	/* 33 ms of wall with a sleep is not loud, 40 ms of work is */
	struct sp_record g40 = rec(SP_KIND_GRAPHICS, 200, 45);
	g40.phase_ns[SP_GR_SLEEP] = 5 * MS;
	CHECK(sp_loud(&g40, BAR));
	/* a lagged tick is loud whatever its work; a late wake counts as the stall it is */
	struct sp_record lag = rec(SP_KIND_GRAPHICS, 300, 33);
	lag.phase_ns[SP_GR_SLEEP] = 30 * MS;
	lag.value[0] = 1;
	CHECK(sp_loud(&lag, BAR));
	struct sp_record late = rec(SP_KIND_GRAPHICS, 300, 33);
	late.phase_ns[SP_GR_SLEEP] = 30 * MS;
	late.phase_ns[SP_GR_WAKE_LATE] = 41 * MS;
	CHECK(sp_stall_ns(&late) == 41 * MS && sp_loud(&late, BAR));
	/* the other kinds: the wall */
	struct sp_record v38 = rec(SP_KIND_VIDEO_OUT, 100, 38), v40 = rec(SP_KIND_VIDEO_OUT, 150, 40);
	CHECK(!sp_loud(&v38, BAR) && sp_loud(&v40, BAR));
	struct sp_record o100 = rec(SP_KIND_OUTPUT_VIDEO, 100, 100);
	CHECK(sp_loud(&o100, BAR));

	/* the window: nothing slow = no line */
	struct sp_window w;
	sp_window_reset(&w, 0);
	char line[512];
	CHECK(sp_window_format(line, sizeof(line), &w, 5000 * MS, BAR) == 0 && line[0] == 0);

	/* counts hold every record; the worst line is only for a quiet one (a loud one has its own) */
	sp_window_add(&w, &g, false);
	struct sp_record g2 = rec(SP_KIND_GRAPHICS, 400, 31);
	sp_window_add(&w, &g2, false);
	sp_window_add(&w, &g, false);
	sp_window_add(&w, &g40, true);
	sp_window_add(&w, &v38, false);
	sp_window_add(&w, &o100, true);
	CHECK(sp_window_format(line, sizeof(line), &w, 5000 * MS, BAR) > 0);
	if (strcmp(line, "stall-probe: last 5.0 s, over 20.0 ms: output_video 1 (worst 100.00ms), "
			 "graphics loop 4 (worst 40.00ms), video output thread 1 (worst 38.00ms); 2 logged singly")) {
		fprintf(stderr, "%s\n", line);
		return 2;
	}
	CHECK(sp_window_worst_quiet(&w, SP_KIND_GRAPHICS)->start_ns == 400 * MS);
	CHECK(sp_window_worst_quiet(&w, SP_KIND_VIDEO_OUT)->start_ns == 100 * MS);
	CHECK(sp_window_worst_quiet(&w, SP_KIND_OUTPUT_VIDEO) == NULL);
	CHECK(sp_window_worst_quiet(&w, SP_KIND_ASYNC_TICK) == NULL);

	/* a kind the header does not know is counted nowhere and never indexes out of the arrays */
	struct sp_record bad = rec(77, 1, 100);
	sp_window_add(&w, &bad, false);
	CHECK(sp_window_worst_quiet(&w, 77) == NULL);

	sp_window_reset(&w, 5000 * MS);
	CHECK(sp_window_format(line, sizeof(line), &w, 10000 * MS, BAR) == 0);
	CHECK(sp_window_worst_quiet(&w, SP_KIND_GRAPHICS) == NULL);
	return 0;
}
"#;

#[test]
fn only_loud_records_get_their_own_line_163() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("stall_probe_quiet_163_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the scratch dir");
    let src = dir.join("harness.c");
    let bin = dir.join("harness.bin");
    fs::write(&src, HARNESS).expect("write the harness");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let out = Command::new(&cc)
        .args(["-std=gnu11", "-Wall", "-Wextra", "-Werror", "-O1", "-I"])
        .arg(root().join(LIBOBS))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#163: run the C compiler");
    assert!(
        out.status.success(),
        "obs#163: the harness does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#163: run the harness");
    assert!(
        run.status.success(),
        "obs#163: exit {:?}\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The helper thread's loop uses them: a single line only for a loud record, a summary per 5 s,
/// and the last window at stop.
#[test]
fn the_helper_thread_summarises_every_five_seconds_163() {
    let c = fs::read_to_string(root().join(LIBOBS).join("obs-stall-probe.c"))
        .expect("obs#163: read obs-stall-probe.c");
    let main = &c[c
        .find("static void *sp_thread_main(void *arg)\n{")
        .expect("obs#163: the helper thread")..];
    let main = &main[..main.find("\n}\n").expect("obs#163: its end")];
    let flat = main.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "const bool loud = sp_loud(&batch[i], slow_ns);",
        "const bool logged = loud && sp_log_record(&batch[i], &rate);",
        "sp_window_add(&window, &batch[i], logged);",
        "if (now - window.start_ns >= SP_WINDOW_NS || stop) {",
        "sp_log_window(&window, now, slow_ns);",
        "sp_window_reset(&window, now);",
    ] {
        assert!(
            flat.contains(needle),
            "obs#163: sp_thread_main lacks `{needle}`"
        );
    }
    assert!(c.contains("#define SP_WINDOW_NS (5ULL * 1000000000ULL)"));
}
