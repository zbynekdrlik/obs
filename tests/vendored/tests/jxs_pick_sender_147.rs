//! obs#147 (camera-box#1561): the JPEG XS source's "Kamera" pick wrote the picked camera's port and
//! camera id but kept the old camera's `jxs_sender`, so the receiver refused the picked camera's
//! datagrams as foreign (vstack#47) and the input stayed black.
//!
//! A pick that changes the pair now writes the picked manifest entry's sender with it:
//! `inputs[i].sender` (next to `label`), else the entry's own `settings.jxs_sender`, else "" (accept
//! any). Opening the properties and the custom entry never touch `jxs_sender`.
//!
//! The gate lifts the shipped pick block of `jxs-source.cpp` (from the item struct to the end of the
//! modified callback) and runs it against a fake `obs_data`. A C++ compiler is required: the gate
//! fails loudly without one.

use std::fs;
use std::path::Path;
use std::process::Command;

const SOURCE: &str = "vendor/distroav/src/jxs-source.cpp";

/// The pick block: from the item struct to the end of the modified callback.
fn pick_block(src: &str) -> &str {
    let first = "struct jxs_pick_item {";
    let last = "static bool jxs_pick_modified(";
    assert_eq!(src.matches(first).count(), 1, "obs#147: `{first}` once");
    assert_eq!(src.matches(last).count(), 1, "obs#147: `{last}` once");
    let start = src.find(first).unwrap();
    let callback = src.find(last).unwrap();
    let end = src[callback..]
        .find("\n}\n")
        .expect("obs#147: the callback does not end")
        + callback
        + 3;
    &src[start..end]
}

/// The settings keys as shipped, so a renamed key cannot pass against a stale copy here.
fn shipped_keys(src: &str) -> String {
    ["PORT", "CAMERA", "PICK", "SENDER"]
        .map(|key| {
            let define = format!("#define PROP_JXS_{key} ");
            src.lines()
                .find(|line| line.starts_with(&define))
                .unwrap_or_else(|| panic!("obs#147: no `{define}` in {SOURCE}"))
        })
        .join("\n")
}

const HARNESS: &str = r#"
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <string>
#include <vector>
#include "jxs-source-decide.h"

struct obs_data;
struct obs_data_array {
	std::vector<obs_data *> items;
};
struct obs_data {
	std::map<std::string, long long> ints;
	std::map<std::string, std::string> strs;
	std::map<std::string, obs_data *> objs;
	std::map<std::string, obs_data_array *> arrs;
};
typedef struct obs_data obs_data_t;
typedef struct obs_data_array obs_data_array_t;
struct obs_property_t {
	int items;
};
struct obs_properties_t {};
struct obs_source_t {
	obs_data *settings;
};
struct jxs_source {
	obs_source_t *source;
};

static int refs = 0;
static obs_data *manifest_file = nullptr;

static obs_data_t *obs_data_create_from_json_file(const char *)
{
	if (manifest_file)
		refs++;
	return manifest_file;
}
static void obs_data_release(obs_data_t *d)
{
	if (d)
		refs--;
}
static void obs_data_array_release(obs_data_array_t *a)
{
	if (a)
		refs--;
}
static obs_data_array_t *obs_data_get_array(obs_data_t *d, const char *k)
{
	if (!d || !d->arrs.count(k))
		return nullptr;
	refs++;
	return d->arrs[k];
}
static size_t obs_data_array_count(obs_data_array_t *a)
{
	return a ? a->items.size() : 0;
}
static obs_data_t *obs_data_array_item(obs_data_array_t *a, size_t i)
{
	refs++;
	return a->items[i];
}
static obs_data_t *obs_data_get_obj(obs_data_t *d, const char *k)
{
	if (!d || !d->objs.count(k))
		return nullptr;
	refs++;
	return d->objs[k];
}
static long long obs_data_get_int(obs_data_t *d, const char *k)
{
	return d && d->ints.count(k) ? d->ints[k] : 0;
}
static void obs_data_set_int(obs_data_t *d, const char *k, long long v)
{
	d->ints[k] = v;
}
static const char *obs_data_get_string(obs_data_t *d, const char *k)
{
	return d && d->strs.count(k) ? d->strs[k].c_str() : "";
}
static void obs_data_set_string(obs_data_t *d, const char *k, const char *v)
{
	d->strs[k] = v;
}
static obs_data_t *obs_source_get_settings(const obs_source_t *s)
{
	refs++;
	return s->settings;
}
static size_t obs_property_list_add_string(obs_property_t *p, const char *, const char *)
{
	return (size_t)p->items++;
}

#define LOG_WARNING 200
#define obs_log(level, ...) ((void)(level), printf("log: "), printf(__VA_ARGS__), printf("\n"))

SHIPPED_KEYS
#define JXS_SEED_MANIFEST "/fake/jxs-seed.json"

LIFTED

static int fails = 0;

/* sender: inputs[i].sender; own: inputs[i].settings.jxs_sender (nullptr = the key is absent) */
static obs_data *entry(long long port, long long camera, const char *sender, const char *own)
{
	obs_data *e = new obs_data();
	obs_data *st = new obs_data();
	st->ints["jxs_port"] = port;
	st->ints["jxs_camera"] = camera;
	if (own)
		st->strs["jxs_sender"] = own;
	if (sender)
		e->strs["sender"] = sender;
	e->objs["settings"] = st;
	return e;
}

/* an input seeded for CAM1 (7001, 10.77.9.61); the operator picks `pick` */
static void pick(const char *what, const char *pick_value, bool want_refresh, long long port, long long camera,
		 const char *sender)
{
	obs_data st;
	st.ints["jxs_port"] = 7001;
	st.ints["jxs_camera"] = 1;
	st.strs["jxs_sender"] = "10.77.9.61";
	st.strs["jxs_pick"] = pick_value;
	const bool refresh = jxs_pick_modified(nullptr, nullptr, &st);
	const bool ok = refresh == want_refresh && st.ints["jxs_port"] == port && st.ints["jxs_camera"] == camera &&
			st.strs["jxs_sender"] == sender && refs == 0;
	printf("%s %s: refresh=%d port=%lld camera=%lld sender=[%s] refs=%d\n", ok ? "ok  " : "FAIL", what, refresh,
	       st.ints["jxs_port"], st.ints["jxs_camera"], st.strs["jxs_sender"].c_str(), refs);
	if (!ok)
		fails++;
}

int main()
{
	const std::string too_long(CB_JXS_SENDER_MAX, '1');
	obs_data_array inputs;
	inputs.items = {entry(7001, 1, "10.77.9.61", nullptr),
			entry(7002, 2, "10.77.9.62", nullptr),
			entry(7003, 3, nullptr, nullptr),
			entry(7100, 100, nullptr, "10.77.9.202"),
			entry(7004, 4, "  10.77.9.64\t", "10.0.0.1"),
			entry(7005, 5, too_long.c_str(), nullptr),
			entry(7006, 6, "", "10.77.9.66"),
			entry(7007, 7, too_long.c_str(), "10.77.9.202"),
			entry(7008, 8, "cam8.lan", "10.77.9.202"),
			entry(7010, 10, nullptr, "10.77.9"),
			entry(7011, 11, "10.77.9.256", nullptr),
			entry(7012, 12, "10.77.9.071", nullptr),
			entry(7013, 13, "255.0.10.9", nullptr)};
	obs_data manifest;
	manifest.arrs["inputs"] = &inputs;
	manifest_file = &manifest;

	pick("CAM2 writes its port and its sender", "7002:2", true, 7002, 2, "10.77.9.62");
	pick("an entry without a sender accepts any", "7003:3", true, 7003, 3, "");
	pick("the program entry keeps its own jxs_sender", "7100:100", true, 7100, 100, "10.77.9.202");
	pick("the input-level sender wins, trimmed", "7004:4", true, 7004, 4, "10.77.9.64");
	pick("an oversized sender accepts any, never the old camera's", "7005:5", true, 7005, 5, "");
	pick("an empty input-level sender falls back to the entry's own", "7006:6", true, 7006, 6, "10.77.9.66");
	/* review: a sender the receiver would refuse leaves the OLD camera's filter on, so it reads as
	 * none; a refused input-level sender never takes the entry's other one */
	pick("an oversized sender never falls back", "7007:7", true, 7007, 7, "");
	pick("a host name is no sender", "7008:8", true, 7008, 8, "");
	pick("a short address is no sender", "7010:10", true, 7010, 10, "");
	pick("an octet past 255 is no sender", "7011:11", true, 7011, 11, "");
	pick("a leading zero is no sender (the library refuses it)", "7012:12", true, 7012, 12, "");
	pick("0 and 255 are octets", "7013:13", true, 7013, 13, "255.0.10.9");
	pick("a pick the manifest no longer lists accepts any", "7009:9", true, 7009, 9, "");
	pick("the custom entry changes nothing", CB_JXS_PICK_CUSTOM, false, 7001, 1, "10.77.9.61");

	/* opening the properties: the shown pick follows the pair, libobs then runs the callback once;
	 * a sender the operator typed stays */
	{
		obs_data st;
		st.ints["jxs_port"] = 7002;
		st.ints["jxs_camera"] = 2;
		st.strs["jxs_sender"] = "10.77.9.99";
		st.strs["jxs_pick"] = "7001:1";
		obs_source_t source = {&st};
		jxs_source s = {&source};
		obs_property_t list = {0};
		jxs_pick_list(&list, &s);
		const bool refresh = jxs_pick_modified(nullptr, nullptr, &st);
		const bool ok = !refresh && st.strs["jxs_pick"] == "7002:2" && st.strs["jxs_sender"] == "10.77.9.99" &&
				list.items == 14 && refs == 0;
		printf("%s opening the properties keeps a typed sender: [%s] items=%d refs=%d\n", ok ? "ok  " : "FAIL",
		       st.strs["jxs_sender"].c_str(), list.items, refs);
		if (!ok)
			fails++;
	}

	/* the new pair reopens the receiver, which then takes the new sender (jxs_sender_134 pins that) */
	{
		const cb_jxs_config a = {7001, 1, 0, 100, {0}, 0};
		const cb_jxs_config b = {7002, 2, 0, 100, {0}, 0};
		if (!cb_jxs_reopen_needed(a, b)) {
			printf("FAIL a picked pair must reopen the receiver\n");
			fails++;
		}
	}

	manifest_file = nullptr;
	pick("no manifest accepts any", "7002:2", true, 7002, 2, "");
	printf("checked, %d failure(s)\n", fails);
	return fails ? 1 : 0;
}
"#;

#[test]
fn a_kamera_pick_writes_the_picked_camera_s_sender() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src = fs::read_to_string(root.join(SOURCE))
        .unwrap_or_else(|e| panic!("obs#147: read {SOURCE}: {e}"));
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("jxs_pick_sender_147_{}", std::process::id()));
    fs::create_dir_all(&dir).expect("obs#147: create the scratch dir");
    let harness = dir.join("harness.cpp");
    let bin = dir.join("harness.bin");
    let code = HARNESS
        .replace("SHIPPED_KEYS", &shipped_keys(&src))
        .replace("LIFTED", pick_block(&src));
    fs::write(&harness, code).expect("obs#147: write the harness");
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let out = Command::new(&cxx)
        .args(["-std=gnu++17", "-Wall", "-Wextra", "-Werror", "-O1", "-I"])
        .arg(root.join("vendor/distroav/src"))
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap_or_else(|e| panic!("obs#147: could not run the C++ compiler `{cxx}` ({e})"));
    assert!(
        out.status.success(),
        "obs#147: the lifted pick block does not build:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin)
        .output()
        .expect("obs#147: the harness did not run");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success() && stdout.contains("checked, 0 failure(s)"),
        "obs#147: the pick left a wrong sender:\n{stdout}"
    );
    let _ = fs::remove_dir_all(&dir);
}
