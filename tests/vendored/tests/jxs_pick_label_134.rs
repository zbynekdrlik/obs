//! obs#134 (camera-box#1561): the JPEG XS source's "Kamera" list labelled every manifest entry
//! `CAM%u (UDP %u)`, so the stream box showed "CAM100 (UDP 7100)" for strih's program. A manifest
//! entry may now carry an optional input-level `label` (`inputs[i].label`, next to `settings`;
//! camera-box's seeder renders e.g. "STRIH-SNV program"). With one, the list shows
//! `<label> (UDP <port>)`; without one (or an empty/blank one), today's label stays.
//!
//! The label is manifest text, so it is cleaned: control bytes are dropped, the ends trimmed, and
//! the name is capped at 64 bytes on a UTF-8 boundary. `jxs-source-decide.h` is compiled as is.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const JXS_SOURCE_CPP: &str = "vendor/distroav/src/jxs-source.cpp";

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("obs#134: read {rel}: {e}"))
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

const HARNESS_C: &str = r#"
#include "jxs-source-decide.h"
#include <stdio.h>
#include <string.h>

static int check(const char *name, long long port, long long camera, bool want_ok, const char *want)
{
    char buf[CB_JXS_PICK_LABEL_MAX];
    const bool ok = cb_jxs_pick_label_named(buf, sizeof buf, port, camera, name);
    if (ok != want_ok || strcmp(buf, want) != 0) {
        fprintf(stderr, "FAIL: name=[%s] port=%lld camera=%lld -> ok=%d [%s], want ok=%d [%s]\n",
                name ? name : "(null)", port, camera, ok, buf, want_ok, want);
        return 1;
    }
    return 0;
}

int main(void)
{
    int bad = 0;
    char x64[65], x63c[66], x100[101], want64[80];
    memset(x64, 'x', 64); x64[64] = '\0';
    memset(x100, 'x', 100); x100[100] = '\0';
    memset(x63c, 'x', 63); memcpy(x63c + 63, "\xc4\x8d", 3); /* 63 x + "č" = 65 bytes */
    snprintf(want64, sizeof want64, "%s (UDP 7100)", x64);

    bad |= check("STRIH-SNV program", 7100, 100, true, "STRIH-SNV program (UDP 7100)");
    bad |= check(NULL, 7100, 100, true, "CAM100 (UDP 7100)");
    bad |= check("", 7100, 100, true, "CAM100 (UDP 7100)");
    bad |= check("  \t ", 7100, 100, true, "CAM100 (UDP 7100)");
    bad |= check("  A\tB\n\nC  ", 7100, 100, true, "A B C (UDP 7100)"); /* review: an inner control run is one space */
    bad |= check("A\xc2\x85" "B\xe2\x80\xa8" "C", 7100, 100, true, "A B C (UDP 7100)"); /* C1 NEL and U+2028 too */
    bad |= check("\t\x01", 7100, 100, true, "CAM100 (UDP 7100)");
    bad |= check("Kamera \xc4\x8d" "1", 7101, 1, true, "Kamera \xc4\x8d" "1 (UDP 7101)");
    bad |= check(x100, 7100, 100, true, want64);
    bad |= check(x64, 7100, 100, true, want64);
    {
        char want[80];
        char x63[64];
        memset(x63, 'x', 63); x63[63] = '\0';
        snprintf(want, sizeof want, "%s (UDP 7100)", x63);
        bad |= check(x63c, 7100, 100, true, want); /* the cut never splits "č" */
    }
    /* review: 3- and 4-byte sequences are never split either, at every cut offset */
    {
        const char *seqs[] = {"\xe2\x82\xac", "\xf0\x9f\x8e\xa5"}; /* "€", "🎥" */
        for (int k = 0; k < 2; k++) {
            const size_t sl = strlen(seqs[k]);
            for (size_t pre = 64 - sl + 1; pre <= 63; pre++) {
                char in[80], want[96], keep[65];
                memset(in, 'x', pre); memcpy(in + pre, seqs[k], sl + 1);
                memset(keep, 'x', pre); keep[pre] = '\0';
                snprintf(want, sizeof want, "%s (UDP 7100)", keep);
                bad |= check(in, 7100, 100, true, want);
            }
            char fit[80], wantfit[96];
            memset(fit, 'x', 64 - sl); memcpy(fit + 64 - sl, seqs[k], sl + 1); /* exactly 64 bytes */
            snprintf(wantfit, sizeof wantfit, "%s (UDP 7100)", fit);
            bad |= check(fit, 7100, 100, true, wantfit);
        }
    }
    bad |= check("STRIH-SNV program", 0, 100, false, "");
    bad |= check("STRIH-SNV program", 7100, 256, false, "");

    /* the longest label fits the list buffer */
    if (CB_JXS_PICK_LABEL_MAX < CB_JXS_PICK_NAME_MAX + sizeof(" (UDP 65535)")) {
        fprintf(stderr, "FAIL: CB_JXS_PICK_LABEL_MAX %d too small\n", (int)CB_JXS_PICK_LABEL_MAX);
        bad = 1;
    }
    if (CB_JXS_PICK_NAME_MAX != 64) {
        fprintf(stderr, "FAIL: CB_JXS_PICK_NAME_MAX %d\n", (int)CB_JXS_PICK_NAME_MAX);
        bad = 1;
    }
    /* a too-small buffer fails cleanly */
    {
        char small[8];
        if (cb_jxs_pick_label_named(small, sizeof small, 7100, 100, "STRIH-SNV program") || small[0] != '\0') {
            fprintf(stderr, "FAIL: a small buffer must fail with an empty string\n");
            bad = 1;
        }
    }
    if (!bad)
        printf("ok\n");
    return bad;
}
"#;

#[test]
fn the_kamera_list_shows_the_manifest_label_134() {
    let dir = std::env::temp_dir().join(format!("obs134-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("h.c");
    let bin = dir.join("h");
    fs::write(&src, HARNESS_C).unwrap();
    let out = Command::new("cc")
        .args(["-std=gnu17", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(root().join("vendor/distroav/src"))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("obs#134: a C compiler (cc) is required -- this gate never skips");
    assert!(
        out.status.success(),
        "obs#134: the harness does not compile:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#134: run the harness");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "obs#134: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "ok");
}

#[test]
fn the_declared_cameras_read_the_input_level_label_134() {
    let cpp = squash(&read(JXS_SOURCE_CPP));
    let start = cpp
        .find("static std::vector<jxs_pick_item> jxs_declared_cameras(const char *path)")
        .expect("obs#134: jxs_declared_cameras is gone");
    let body = &cpp[start..];
    let body = &body[..body.find("return items; }").expect("obs#134: no end")];
    assert!(
        body.contains("obs_data_get_string(input, \"label\")"),
        "{JXS_SOURCE_CPP}: obs#134 the label must be read at the input level (inputs[i].label)"
    );
    assert!(
        body.contains("cb_jxs_pick_label_named(label, sizeof label, port, camera,"),
        "{JXS_SOURCE_CPP}: obs#134 the list label must come from cb_jxs_pick_label_named"
    );
}
