//! Interface catalog (FND-01).
//!
//! An interface is a named, versioned set of action names that more than one
//! plugin may implement (`stt` by `stt` and `speech`, `tts` by `tts` and
//! `speech`). A plugin claims one in `plugin.json` with
//! `"implements": ["stt@1"]`; the operator picks the implementation with
//! `providers: { stt: speech }` in the kernel config.
//!
//! The catalog is compiled in from `interfaces/*.json`, so the kernel, vynm
//! and CI all read the same definitions.

use serde::Deserialize;
use std::sync::OnceLock;

/// One catalog entry.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub version: u32,
    #[serde(default)]
    pub description: String,
    /// Every action an implementation must declare.
    pub actions: Vec<String>,
}

const SOURCES: &[&str] = &[
    include_str!("../interfaces/stt.json"),
    include_str!("../interfaces/tts.json"),
];

/// Every known interface.
pub fn catalog() -> &'static [Interface] {
    static CATALOG: OnceLock<Vec<Interface>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        SOURCES
            .iter()
            .map(|s| serde_json::from_str(s).expect("interfaces/*.json is valid"))
            .collect()
    })
}

/// Parse an `implements` entry: `stt@1` → (`stt`, 1). A bare `stt` means
/// version 1.
pub fn parse_ref(s: &str) -> Option<(&str, u32)> {
    let (name, version) = match s.split_once('@') {
        Some((n, v)) => (n, v.parse().ok()?),
        None => (s, 1),
    };
    (!name.is_empty()).then_some((name, version))
}

/// Look up `stt@1` (or `stt`) in the catalog.
pub fn lookup(reference: &str) -> Option<&'static Interface> {
    let (name, version) = parse_ref(reference)?;
    catalog()
        .iter()
        .find(|i| i.name == name && i.version == version)
}

/// Names of the interfaces (any version) that contain `action`.
pub fn interfaces_of(action: &str) -> impl Iterator<Item = &'static str> + '_ {
    catalog()
        .iter()
        .filter(move |i| i.actions.iter().any(|a| a == action))
        .map(|i| i.name.as_str())
}

/// Check one `implements` entry against the actions a plugin declares.
/// Returns the problem, if any: unknown interface or missing actions.
pub fn check_implements(reference: &str, declared: &[&str]) -> Result<(), String> {
    let iface = lookup(reference).ok_or_else(|| format!("unknown interface '{reference}'"))?;
    let missing: Vec<&str> = iface
        .actions
        .iter()
        .map(String::as_str)
        .filter(|a| !declared.contains(a))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "implements '{reference}' but does not declare {}",
            missing.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_parses_and_names_are_unique() {
        let c = catalog();
        assert!(c.len() >= 2);
        let mut names: Vec<(&str, u32)> = c.iter().map(|i| (i.name.as_str(), i.version)).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), c.len());
        assert!(c.iter().all(|i| !i.actions.is_empty()));
    }

    #[test]
    fn refs_and_lookup() {
        assert_eq!(parse_ref("stt@1"), Some(("stt", 1)));
        assert_eq!(parse_ref("tts"), Some(("tts", 1)));
        assert_eq!(parse_ref("stt@x"), None);
        assert_eq!(parse_ref("@1"), None);
        assert!(lookup("stt@1").is_some());
        assert!(lookup("stt@9").is_none());
        assert_eq!(interfaces_of("tts_speak").collect::<Vec<_>>(), ["tts"]);
        assert_eq!(interfaces_of("note_create").count(), 0);
    }

    #[test]
    fn implements_needs_every_action() {
        let all = [
            "stt_listen_start",
            "stt_listen_stop",
            "stt_models",
            "stt_transcribe",
            "extra",
        ];
        assert_eq!(check_implements("stt@1", &all), Ok(()));
        let err = check_implements("stt@1", &all[1..]).unwrap_err();
        assert!(err.contains("stt_listen_start"), "{err}");
        assert!(check_implements("nope@1", &all).is_err());
    }
}
