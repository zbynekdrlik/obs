//! The settings of this box's OBS (rig-service contract, section 1; obs#176): each JPEG XS input's
//! port, camera, sender, pin and cap, and the program audio's offset.
//!
//! OBS is the truth: a read asks it, so an operator's pick in the Kamera list is in the answer. A
//! change is also saved to a file, because camera-box's launch seeding heals the inputs from its
//! seeds: [`seeded`] lays the saved values over a seed, and camera-box gives its seeders that.

use crate::obs::Session;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// `JXS_SOURCE_ID` of vendor/distroav/src/jxs-source.cpp.
pub const JXS_KIND: &str = "camera_box_jxs_source";
pub const CONFIG_VERSION: i64 = 1;

const PORT: (i64, i64) = (1, 65535);
const CAMERA: (i64, i64) = (0, 255);
/// `CB_JXS_LATENCY_MS_MIN` / `_MAX` (jxs-source-decide.h).
const PIN_MS: (i64, i64) = (3, 2000);
/// `CB_JXS_MAX_BPP_LIMIT` (jxs-source-decide.h).
const MAX_BPP: (i64, i64) = (0, 12);
/// obs-websocket's own range of `SetInputAudioSyncOffset`.
const OFFSET_MS: (i64, i64) = (-950, 20000);
/// `CB_JXS_PORT_DEFAULT` (jxs-source-decide.h).
const PORT_DEFAULT: i64 = 7000;

const OFFSET_KEY: &str = "program_audio_offset_ms";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Input {
    pub port: i64,
    pub camera: i64,
    pub sender: String,
    pub pin_ms: i64,
    pub max_bpp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub version: i64,
    pub inputs: BTreeMap<String, Input>,
    /// `None` = this box names no program audio input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_audio_offset_ms: Option<i64>,
}

/// The member `key` of the object at `at`, by its full name in an error.
fn named(at: &str, key: &str) -> String {
    if at.is_empty() {
        key.into()
    } else {
        format!("{at}.{key}")
    }
}

fn object<'a>(v: &'a Value, name: &str) -> Result<&'a Map<String, Value>, String> {
    v.as_object()
        .ok_or_else(|| format!("{name} must be an object"))
}

/// Every key of `o` is in `known`, and every one of `needed` is there.
fn keys(o: &Map<String, Value>, at: &str, known: &[&str], needed: &[&str]) -> Result<(), String> {
    if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!("{} is not a setting", named(at, k)));
    }
    match needed.iter().find(|k| !o.contains_key(**k)) {
        Some(k) => Err(format!("{} is missing", named(at, k))),
        None => Ok(()),
    }
}

fn int(v: &Value, name: &str, (min, max): (i64, i64)) -> Result<i64, String> {
    v.as_i64()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("{name} must be a whole number from {min} to {max}, not {v}"))
}

/// `cb_jxs_ipv4_ok` (jxs-source-decide.h) without 0.0.0.0, or "" for anyone.
fn sender_ok(s: &str) -> bool {
    s.is_empty()
        || s.parse::<std::net::Ipv4Addr>()
            .is_ok_and(|a| !a.is_unspecified())
}

impl Input {
    fn parse(v: &Value, name: &str) -> Result<Input, String> {
        const KEYS: [&str; 5] = ["port", "camera", "sender", "pin_ms", "max_bpp"];
        let o = object(v, name)?;
        keys(o, name, &KEYS, &KEYS)?;
        let sender = o["sender"]
            .as_str()
            .filter(|s| sender_ok(s))
            .ok_or_else(|| {
                format!(
                    "{name}.sender must be an IPv4 address or empty (any sender), not {}",
                    o["sender"]
                )
            })?;
        let number = |key: &str, range| int(&o[key], &named(name, key), range);
        Ok(Input {
            port: number("port", PORT)?,
            camera: number("camera", CAMERA)?,
            sender: sender.into(),
            pin_ms: number("pin_ms", PIN_MS)?,
            max_bpp: number("max_bpp", MAX_BPP)?,
        })
    }

    /// What the input runs on: OBS's settings, bounded as the input itself bounds them
    /// (`cb_jxs_port` and its neighbours in jxs-source-decide.h).
    fn from_obs(settings: &Map<String, Value>) -> Input {
        let number = |key: &str| settings.get(key).and_then(Value::as_i64).unwrap_or(0);
        let or = |v: i64, (min, max): (i64, i64), other| {
            if (min..=max).contains(&v) {
                v
            } else {
                other
            }
        };
        Input {
            port: or(number("jxs_port"), PORT, PORT_DEFAULT),
            camera: or(number("jxs_camera"), CAMERA, 0),
            sender: settings
                .get("jxs_sender")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .into(),
            pin_ms: number("genlock_latency_ms_src").clamp(PIN_MS.0, PIN_MS.1),
            max_bpp: or(number("jxs_max_bpp"), MAX_BPP, 0),
        }
    }

    /// The same values under OBS's names, which are also the seed's.
    fn obs_settings(&self) -> [(&'static str, Value); 5] {
        [
            ("jxs_port", json!(self.port)),
            ("jxs_camera", json!(self.camera)),
            ("jxs_sender", json!(self.sender)),
            ("genlock_latency_ms_src", json!(self.pin_ms)),
            ("jxs_max_bpp", json!(self.max_bpp)),
        ]
    }
}

impl Settings {
    /// A whole config. An error starts with the name of the field it is about.
    pub fn from_json(text: &str) -> Result<Settings, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("body is not JSON: {e}"))?;
        let o = object(&v, "body")?;
        keys(
            o,
            "",
            &["version", "inputs", OFFSET_KEY],
            &["version", "inputs"],
        )?;
        int(&o["version"], "version", (CONFIG_VERSION, CONFIG_VERSION))?;
        let mut inputs = BTreeMap::new();
        let mut ports: BTreeMap<i64, &str> = BTreeMap::new();
        for (name, v) in object(&o["inputs"], "inputs")? {
            let at = named("inputs", name);
            let input = Input::parse(v, &at)?;
            // The second input could not listen, and the launch seeding refuses such a seed whole.
            if let Some(other) = ports.insert(input.port, name) {
                return Err(format!(
                    "{at}.port {} is the port of {other} already: one port, one input",
                    input.port
                ));
            }
            inputs.insert(name.clone(), input);
        }
        Ok(Settings {
            version: CONFIG_VERSION,
            inputs,
            program_audio_offset_ms: match o.get(OFFSET_KEY) {
                Some(v) => Some(int(v, OFFSET_KEY, OFFSET_MS)?),
                None => None,
            },
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("settings serialize")
    }

    /// The revision for `ETag` / `If-Match`: a 64-bit FNV-1a of the JSON text, quoted, as every
    /// vstack service makes it (vstack's rig/service).
    pub fn etag(&self) -> String {
        let hash = self
            .to_json()
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
            });
        format!("\"{hash:016x}\"")
    }

    /// `want` is about exactly what this OBS has: no input more or less, an offset only where
    /// there is a program audio input.
    fn same_shape(&self, want: &Settings) -> Result<(), String> {
        if let Some(n) = want.inputs.keys().find(|n| !self.inputs.contains_key(*n)) {
            return Err(format!("inputs.{n} is not a JPEG XS input of this OBS"));
        }
        if let Some(n) = self.inputs.keys().find(|n| !want.inputs.contains_key(*n)) {
            return Err(format!("inputs.{n} is missing"));
        }
        match (self.program_audio_offset_ms, want.program_audio_offset_ms) {
            (Some(_), None) => Err(format!("{OFFSET_KEY} is missing")),
            (None, Some(_)) => Err(format!(
                "{OFFSET_KEY} is not a setting here: this box names no program audio input"
            )),
            _ => Ok(()),
        }
    }
}

/// Whether an `If-Match` lets a write replace the config tagged `now` (RFC 9110 13.1.1): `*`, or a
/// list that names the tag. A weak tag never matches.
pub fn if_match_allows(header: &str, now: &str) -> bool {
    header.trim() == "*" || header.split(',').any(|t| t.trim() == now)
}

pub fn schema(live: &Settings) -> Value {
    let number = |title: &str, unit: Option<&str>, (min, max): (i64, i64), text: &str| {
        let mut v = json!({"title": title, "description": text, "type": "integer",
            "minimum": min, "maximum": max});
        if let Some(unit) = unit {
            v["unit"] = json!(unit);
        }
        v
    };
    let group = |title: &str, text: &str, properties: Map<String, Value>| {
        json!({"title": title, "description": text, "type": "object",
            "additionalProperties": false,
            "required": properties.keys().collect::<Vec<_>>(),
            "properties": properties})
    };
    let input = |name: &str| {
        let mut p = Map::new();
        p.insert(
            "port".into(),
            number(
                "Port",
                None,
                PORT,
                "The UDP port this input listens on. One port, one input.",
            ),
        );
        p.insert(
            "camera".into(),
            number(
                "Camera",
                None,
                CAMERA,
                "The camera's number in its picture stream; 0 = the first one heard.",
            ),
        );
        p.insert(
            "sender".into(),
            json!({"title": "Sender", "type": "string",
                "description": "The camera's IPv4 address: pictures from any other are dropped. Empty = from anyone. Change it together with the camera.",
                "pattern": "^([0-9]{1,3}(\\.[0-9]{1,3}){3})?$"}),
        );
        p.insert(
            "pin_ms".into(),
            number(
                "Latency pin",
                Some("ms"),
                PIN_MS,
                "How long after its capture a picture is shown.",
            ),
        );
        p.insert(
            "max_bpp".into(),
            number(
                "Most bits per pixel",
                Some("bpp"),
                MAX_BPP,
                "The highest quality this input asks its sender for; 0 = no limit.",
            ),
        );
        group(name, "One JPEG XS input of this OBS.", p)
    };
    let mut p = Map::new();
    p.insert(
        "version".into(),
        json!({"title": "Config format", "type": "integer", "const": CONFIG_VERSION}),
    );
    p.insert(
        "inputs".into(),
        group(
            "JPEG XS inputs",
            "Every JPEG XS input this OBS has. Refused while OBS streams or records.",
            live.inputs.keys().map(|n| (n.clone(), input(n))).collect(),
        ),
    );
    if live.program_audio_offset_ms.is_some() {
        p.insert(
            OFFSET_KEY.into(),
            number(
                "Program audio offset",
                Some("ms"),
                OFFSET_MS,
                "How much later than it arrives the program sound is used, so that it meets the picture.",
            ),
        );
    }
    let mut s = group(
        "OBS inputs",
        "What this box's OBS takes in, and with what latency.",
        p,
    );
    s["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    s
}

/// The program audio input this box's scenes seed names; `None` = it names none, or there is no
/// seed.
fn program_audio_input(scenes_seed: &Path) -> Result<Option<String>, String> {
    let text = match std::fs::read_to_string(scenes_seed) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", scenes_seed.display())),
    };
    let v: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", scenes_seed.display()))?;
    Ok(v[AUDIO_INPUT].as_str().map(str::to_string))
}

const AUDIO_INPUT: &str = "program_audio_input";
const AUDIO_SYNC: &str = "program_audio_sync_ms";

/// This box's OBS, connected.
pub struct Live {
    session: Session,
    audio: Option<String>,
}

impl Live {
    pub async fn open(addr: &str, scenes_seed: &Path) -> Result<Live, String> {
        Ok(Live {
            audio: program_audio_input(scenes_seed)?,
            session: Session::open(addr).await?,
        })
    }

    /// What OBS runs on now.
    pub async fn read(&mut self) -> Result<Settings, String> {
        let kind = json!({"inputKind": JXS_KIND});
        let list = self.session.request("GetInputList", kind.clone()).await?;
        let list = list["inputs"]
            .as_array()
            .ok_or("GetInputList: no list of inputs")?;
        let defaults = self
            .session
            .request("GetInputDefaultSettings", kind)
            .await?;
        let defaults = object(&defaults["defaultInputSettings"], "defaultInputSettings")?;
        let mut inputs = BTreeMap::new();
        for entry in list {
            let name = entry["inputName"]
                .as_str()
                .ok_or("GetInputList: an input without a name")?;
            let got = self
                .session
                .request("GetInputSettings", json!({"inputName": name}))
                .await?;
            // OBS gives only what was set: the rest runs on the defaults
            let mut settings = defaults.clone();
            settings.extend(object(&got["inputSettings"], "inputSettings")?.clone());
            inputs.insert(name.to_string(), Input::from_obs(&settings));
        }
        let program_audio_offset_ms = match &self.audio {
            None => None,
            Some(name) => {
                let got = self
                    .session
                    .request("GetInputAudioSyncOffset", json!({"inputName": name}))
                    .await?;
                Some(
                    got["inputAudioSyncOffset"]
                        .as_i64()
                        .ok_or("GetInputAudioSyncOffset: no offset")?,
                )
            }
        };
        Ok(Settings {
            version: CONFIG_VERSION,
            inputs,
            program_audio_offset_ms,
        })
    }

    /// Why no input may change now: OBS is on air or records.
    pub async fn busy(&mut self) -> Result<Option<&'static str>, String> {
        for (request, why) in [
            ("GetStreamStatus", "OBS streams"),
            ("GetRecordStatus", "OBS records"),
        ] {
            let got = self.session.request(request, json!({})).await?;
            let active = got["outputActive"]
                .as_bool()
                .ok_or_else(|| format!("{request}: no outputActive"))?;
            if active {
                return Ok(Some(why));
            }
        }
        Ok(None)
    }

    /// Write to OBS what differs between `from` and `to` (the same shape).
    async fn write(&mut self, from: &Settings, to: &Settings) -> Result<(), String> {
        for (name, want) in &to.inputs {
            let have = from.inputs[name].obs_settings();
            let differ: Map<String, Value> = want
                .obs_settings()
                .into_iter()
                .zip(have)
                .filter(|((_, w), (_, h))| w != h)
                .map(|((k, w), _)| (k.to_string(), w))
                .collect();
            if differ.is_empty() {
                continue;
            }
            self.session
                .request(
                    "SetInputSettings",
                    json!({"inputName": name, "inputSettings": differ, "overlay": true}),
                )
                .await
                .map_err(|e| format!("inputs.{name} not changed: {e}"))?;
        }
        if let (Some(name), Some(ms)) = (&self.audio, to.program_audio_offset_ms) {
            if from.program_audio_offset_ms != Some(ms) {
                self.session
                    .request(
                        "SetInputAudioSyncOffset",
                        json!({"inputName": name, "inputAudioSyncOffset": ms}),
                    )
                    .await
                    .map_err(|e| format!("{OFFSET_KEY} not changed: {e}"))?;
            }
        }
        Ok(())
    }

    /// Write the change and prove it by a read of OBS.
    pub async fn change(&mut self, from: &Settings, to: &Settings) -> Result<(), String> {
        self.write(from, to).await?;
        let got = self.read().await?;
        if &got == to {
            Ok(())
        } else {
            Err(format!("OBS read back {}", got.to_json()))
        }
    }
}

/// Why a change was refused or failed: the contract's status code follows from it.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// OBS does not run or does not answer: nothing was changed.
    NoObs(String),
    /// The `If-Match` names another revision.
    Stale(String),
    /// The config itself, or the moment.
    Refused(String),
    /// It could not be carried out; what was changed is put back.
    Failed(String),
}

/// Take `want` over: check it against OBS, save it, write what differs, read it back.
/// Returns what OBS ran on before.
pub async fn apply(
    addr: &str,
    scenes_seed: &Path,
    file: &Path,
    want: &Settings,
    if_match: Option<&str>,
) -> Result<Settings, Refusal> {
    let mut live = Live::open(addr, scenes_seed)
        .await
        .map_err(Refusal::NoObs)?;
    let before = live.read().await.map_err(Refusal::NoObs)?;
    let now = before.etag();
    if let Some(tag) = if_match.filter(|t| !if_match_allows(t, &now)) {
        return Err(Refusal::Stale(format!(
            "the config changed since it was read (If-Match {tag}, now {now})"
        )));
    }
    before.same_shape(want).map_err(Refusal::Refused)?;
    let old_file = match std::fs::read(file) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(not_saved(file, &e.to_string())),
    };
    if let Some(why) = live.busy().await.map_err(Refusal::NoObs)? {
        return Err(Refusal::Refused(format!(
            "{why}: its inputs do not change now"
        )));
    }
    let failed = match crate::state::write_file(file, want.to_json().as_bytes()) {
        Err(e) => not_saved(file, &e),
        Ok(()) => match live.change(&before, want).await {
            Ok(()) => return Ok(before),
            Err(e) => {
                // On a new session: the failure may be the old one's.
                let back = async {
                    let mut live = Live::open(addr, scenes_seed).await?;
                    let now = live.read().await?;
                    now.same_shape(&before)?;
                    live.change(&now, &before).await
                }
                .await;
                Refusal::Failed(match back {
                    Ok(()) => format!("{e}; the old values are back"),
                    Err(b) => format!("{e}; and the old values could not be put back: {b}"),
                })
            }
        },
    };
    let restored = match &old_file {
        Some(bytes) => crate::state::write_file(file, bytes),
        None => match std::fs::remove_file(file) {
            Err(e) if file.exists() => Err(e.to_string()),
            _ => Ok(()),
        },
    };
    if let Err(e) = restored {
        tracing::error!(file = %file.display(), error = %e, "could not put the saved config back");
    }
    Err(failed)
}

fn not_saved(file: &Path, e: &str) -> Refusal {
    Refusal::Failed(format!(
        "the config cannot be saved to {}: {e}",
        file.display()
    ))
}

/// The saved config; `None` = nothing was ever set here, the seeds hold.
pub fn saved(file: &Path) -> Result<Option<Settings>, String> {
    match std::fs::read_to_string(file) {
        Ok(text) => Settings::from_json(&text)
            .map(Some)
            .map_err(|e| format!("saved config {}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("saved config {}: {e}", file.display())),
    }
}

/// A launch seed of camera-box with the saved values laid over what it declares: the inputs of its
/// JPEG XS manifest by name (`inputs[].settings`), or the program audio offset of its scenes seed.
/// Nothing is added that the seed does not declare: OBS's scene collection keeps those.
pub fn seeded(seed: &Value, saved: &Settings) -> Result<Value, String> {
    let mut out = seed.clone();
    let mut ports = BTreeMap::new();
    let declared = out.get_mut("inputs").and_then(Value::as_array_mut);
    for entry in declared.into_iter().flatten() {
        let name = entry.get("name").and_then(Value::as_str);
        let name = name.unwrap_or("").to_string();
        let Some(settings) = entry.get_mut("settings").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(input) = saved.inputs.get(&name) {
            for (k, v) in input.obs_settings() {
                settings.insert(k.into(), v);
            }
        }
        if let Some(port) = settings.get("jxs_port").and_then(Value::as_i64) {
            if let Some(other) = ports.insert(port, name.clone()) {
                return Err(format!(
                    "{name} and {other} would both listen on port {port}"
                ));
            }
        }
    }
    if let (true, Some(ms)) = (seed[AUDIO_INPUT].is_string(), saved.program_audio_offset_ms) {
        out[AUDIO_SYNC] = json!(ms);
    }
    Ok(out)
}
