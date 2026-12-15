//! The machine OBS runs on (rig-service contract v2, section 2).
//!
//! On a box mediabox sets up, root writes `/etc/mediabox/machine.json` (`{name, venue, addresses}`,
//! camera-box#1602) and every service reads it. Elsewhere the name and addresses come from this
//! service's own flags. The name is never derived (no hostname fallback): a missing or bad source
//! is a problem the status names.

use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Machine {
    /// The machine's rig name (`strih-snv`, `stream-pp`), not the OS hostname.
    pub name: String,
    /// Every IPv4 address it has on the rig's networks.
    pub addresses: Vec<String>,
}

/// Where the machine comes from.
#[derive(Debug, Clone)]
pub enum Source {
    /// The identity file mediabox writes.
    File(PathBuf),
    /// This service's own config (a box mediabox does not set up).
    Config {
        name: String,
        addresses: Vec<String>,
    },
}

#[derive(Deserialize)]
struct IdentityFile {
    name: String,
    addresses: Vec<String>,
}

/// A rig name: lower-case letters, digits and `-`, starting with a letter or a digit.
pub fn is_rig_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A unicast IPv4 a machine holds on a rig network: never loopback, link-local, unspecified,
/// broadcast or multicast, and written in its canonical form.
pub fn is_rig_ipv4(s: &str) -> bool {
    s.parse::<Ipv4Addr>().is_ok_and(|a| {
        a.to_string() == s
            && !(a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast())
    })
}

fn validate(name: String, addresses: Vec<String>) -> Result<Machine, String> {
    if !is_rig_name(&name) {
        return Err(format!("machine name {name:?} is not a rig name"));
    }
    if addresses.is_empty() {
        return Err("machine has no addresses".into());
    }
    if let Some(bad) = addresses.iter().find(|a| !is_rig_ipv4(a)) {
        return Err(format!("machine address {bad:?} is not a rig IPv4"));
    }
    Ok(Machine { name, addresses })
}

/// Parse the identity file's JSON. Fields this service does not use are ignored.
pub fn parse(text: &str) -> Result<Machine, String> {
    let f: IdentityFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
    validate(f.name, f.addresses)
}

/// Read the machine from its source, or say why it cannot.
pub fn load(source: &Source) -> Result<Machine, String> {
    match source {
        Source::File(path) => read_file(path),
        Source::Config { name, addresses } => validate(name.clone(), addresses.clone()),
    }
}

fn read_file(path: &Path) -> Result<Machine, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("machine identity {}: {e}", path.display()))?;
    parse(&text).map_err(|e| format!("machine identity {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identity_file_gives_name_and_addresses_and_ignores_the_rest() {
        let m = parse(r#"{"name":"strih-snv","venue":"snv","addresses":["10.77.9.202","10.77.8.5"],"dante":"fixed"}"#)
            .unwrap();
        assert_eq!(m.name, "strih-snv");
        assert_eq!(m.addresses, vec!["10.77.9.202", "10.77.8.5"]);
    }

    #[test]
    fn a_bad_name_or_address_is_refused_never_repaired() {
        assert!(parse(r#"{"name":"Strih SNV","addresses":["10.0.0.1"]}"#).is_err());
        assert!(parse(r#"{"name":"strih-snv","addresses":["127.0.0.1"]}"#).is_err());
        assert!(parse(r#"{"name":"strih-snv","addresses":["169.254.1.2"]}"#).is_err());
        assert!(parse(r#"{"name":"strih-snv","addresses":["10.0.0.01"]}"#).is_err());
        assert!(parse(r#"{"name":"strih-snv","addresses":[]}"#).is_err());
        assert!(parse(r#"{"name":"strih-snv"}"#).is_err());
        assert!(parse("not json").is_err());
    }

    #[test]
    fn rig_names() {
        assert!(is_rig_name("strih-snv"));
        assert!(is_rig_name("cam2"));
        assert!(!is_rig_name(""));
        assert!(!is_rig_name("-x"));
        assert!(!is_rig_name("strih_snv"));
    }

    #[test]
    fn a_missing_file_is_a_problem_naming_the_path() {
        let e = load(&Source::File("/nonexistent/machine.json".into())).unwrap_err();
        assert!(e.contains("/nonexistent/machine.json"), "{e}");
    }

    #[test]
    fn config_source_is_validated_the_same_way() {
        let ok = load(&Source::Config {
            name: "stream-pp".into(),
            addresses: vec!["192.168.1.20".into()],
        })
        .unwrap();
        assert_eq!(ok.name, "stream-pp");
        assert!(load(&Source::Config {
            name: "stream-pp".into(),
            addresses: vec!["224.0.0.1".into()],
        })
        .is_err());
    }
}
