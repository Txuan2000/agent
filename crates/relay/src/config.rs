//! `relay.yml`, in the style of dng-ai-gateway's `gateway.yml`: read from the current directory
//! (or `RELAY_CONFIG`), strings may use `${NAME}` / `${NAME:-default}`, and a `.env` next to it fills
//! variables that are not already set. No file: the defaults below.
//!
//! ```yaml
//! server:
//!   addr: "${RELAY_ADDR:-0.0.0.0:8084}"
//!   max_rooms: 256
//!   max_clients_per_room: 8
//!   max_message_bytes: 1048576
//! android:
//!   sha256_cert_fingerprints: ["${RELAY_ANDROID_SHA256:-}"]
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use yaml_rust2::{Yaml, YamlLoader};

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub addr: String,
    pub max_rooms: usize,
    pub max_clients_per_room: usize,
    pub max_message_bytes: usize,
    /// Android App Links: QR links to this relay open the app directly.
    pub android_fingerprints: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self { addr: "0.0.0.0:8084".into(), max_rooms: 256, max_clients_per_room: 8, max_message_bytes: 1 << 20, android_fingerprints: Vec::new() }
    }
}

impl Config {
    /// `RELAY_CONFIG` or `./relay.yml` (with `.env` beside it); defaults when the file is absent.
    pub fn load() -> Result<(Config, Option<PathBuf>), String> {
        let path = std::env::var_os("RELAY_CONFIG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("relay.yml"));
        if !path.exists() {
            if std::env::var_os("RELAY_CONFIG").is_some() {
                return Err(format!("{} not found", path.display()));
            }
            // no file: environment only, like before
            let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
            let mut c = Config::default();
            if let Some(a) = env("RELAY_ADDR") {
                c.addr = a;
            }
            c.android_fingerprints = env("RELAY_ANDROID_SHA256").map(|v| split_list(&v)).unwrap_or_default();
            return Ok((c, None));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let dotenv = path.parent().map(|d| d.join(".env")).map(|p| read_dotenv(&p)).unwrap_or_default();
        let c = Config::parse(&text, &|name| std::env::var(name).ok().filter(|v| !v.is_empty()).or_else(|| dotenv.get(name).cloned()))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok((c, Some(path)))
    }

    pub fn parse(text: &str, var: &dyn Fn(&str) -> Option<String>) -> Result<Config, String> {
        let docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
        let mut c = Config::default();
        let Some(doc) = docs.first() else { return Ok(c) };
        let server = &doc["server"];
        if let Some(a) = str_of(&server["addr"], var)? {
            c.addr = a;
        }
        for (key, slot) in
            [("max_rooms", &mut c.max_rooms), ("max_clients_per_room", &mut c.max_clients_per_room), ("max_message_bytes", &mut c.max_message_bytes)]
        {
            match &server[key] {
                Yaml::BadValue | Yaml::Null => {}
                Yaml::Integer(n) if *n > 0 => *slot = *n as usize,
                other => return Err(format!("server.{key} must be a positive integer, not {other:?}")),
            }
        }
        if let Some(list) = doc["android"]["sha256_cert_fingerprints"].as_vec() {
            for item in list {
                if let Some(v) = str_of(item, var)? {
                    c.android_fingerprints.extend(split_list(&v));
                }
            }
        }
        Ok(c)
    }
}

fn split_list(v: &str) -> Vec<String> {
    v.split(',').map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()).collect()
}

/// A YAML string with `${NAME}` / `${NAME:-default}` expanded (None when empty or absent).
fn str_of(y: &Yaml, var: &dyn Fn(&str) -> Option<String>) -> Result<Option<String>, String> {
    let raw = match y {
        Yaml::String(s) => s.clone(),
        Yaml::Integer(n) => n.to_string(),
        Yaml::BadValue | Yaml::Null => return Ok(None),
        other => return Err(format!("expected a string, not {other:?}")),
    };
    let v = expand(&raw, var)?;
    Ok((!v.trim().is_empty()).then(|| v.trim().to_string()))
}

pub fn expand(source: &str, var: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = source;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let inner = &rest[start + 2..];
        let end = inner.find('}').ok_or("unterminated ${...} substitution")?;
        let (name, default) = match inner[..end].split_once(":-") {
            Some((n, d)) => (n, Some(d)),
            None => (&inner[..end], None),
        };
        if name.is_empty() {
            return Err("empty variable name in ${...}".into());
        }
        match (var(name), default) {
            (Some(v), _) => out.push_str(&v),
            (None, Some(d)) => out.push_str(d),
            (None, None) => return Err(format!("environment variable {name} is required by the config")),
        }
        rest = &inner[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `NAME=value` lines (comments, `export`, quotes); a missing file is empty.
fn read_dotenv(path: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(path) else { return HashMap::new() };
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let l = l.strip_prefix("export ").unwrap_or(l);
            if l.starts_with('#') {
                return None;
            }
            let (k, v) = l.split_once('=')?;
            let v = v.trim();
            let v = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\''))).unwrap_or(v);
            Some((k.trim().to_string(), v.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_gateway_yml() {
        let vars: HashMap<&str, &str> = [("PORT_ADDR", "127.0.0.1:9000"), ("FP", "aa:bb, cc:dd")].into();
        let var = |n: &str| vars.get(n).map(|s| s.to_string());
        let c = Config::parse(
            "server:\n  addr: \"${PORT_ADDR:-0.0.0.0:8084}\"\n  max_clients_per_room: 3\nandroid:\n  sha256_cert_fingerprints:\n    - \"${FP}\"\n    - \"${NONE:-}\"\n",
            &var,
        )
        .unwrap();
        assert_eq!(c.addr, "127.0.0.1:9000");
        assert_eq!(c.max_clients_per_room, 3);
        assert_eq!(c.max_rooms, 256, "unset keys keep their defaults");
        assert_eq!(c.android_fingerprints, vec!["AA:BB", "CC:DD"]);
        let d = Config::parse("server:\n  addr: \"${MISSING:-0.0.0.0:8084}\"\n", &var).unwrap();
        assert_eq!(d.addr, "0.0.0.0:8084");
        assert!(Config::parse("server:\n  addr: \"${MISSING}\"\n", &var).is_err(), "required variable");
        assert!(Config::parse("server:\n  max_rooms: lots\n", &var).is_err());
        assert_eq!(Config::parse("", &var).unwrap(), Config::default());
    }
}
