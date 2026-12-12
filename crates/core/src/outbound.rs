//! Everything that leaves the machine for a cloud model passes through here first:
//! known secret values are removed exactly, secret-looking patterns are masked, user-listed
//! sensitive terms are swapped for placeholders (and swapped back in the reply), and anything
//! that still looks like a credential blocks the request. The UI then shows the result and asks.

use crate::store::redact;
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

/// What would be sent, already cleaned. Only a UI that got the user's consent may send `text`.
#[derive(Debug, Clone, PartialEq)]
pub struct Outbound {
    pub text: String,
    /// How many secrets were removed (exact values + patterns).
    pub redactions: usize,
    /// placeholder -> original term, to restore the reply.
    pub masked: Vec<(String, String)>,
}

impl Outbound {
    /// Put the masked terms back into the cloud model's answer.
    pub fn unmask(&self, reply: &str) -> String {
        self.masked.iter().fold(reply.to_string(), |acc, (ph, term)| acc.replace(ph, term))
    }
}

const SECRET_NAME: &[&str] = &["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "PWD", "CONN", "CREDENTIAL", "AUTH", "PRIVATE", "SAS", "DSN"];

/// Environment variable names that look like they hold a secret.
pub fn is_secret_name(name: &str) -> bool {
    let n = name.to_uppercase();
    SECRET_NAME.iter().any(|s| n.contains(s))
}

/// Values that must never leave: secret-named environment variables of this process and every
/// value in the project's `.env*` files (read by the harness, never shown to the model).
pub fn known_secrets(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::env::vars().filter(|(k, val)| is_secret_name(k) && val.len() >= 6).map(|(_, val)| val).collect();
    if let Ok(dir) = std::fs::read_dir(root) {
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name == ".env" || (name.starts_with(".env.") && !name.ends_with(".example") && !name.ends_with(".sample") && !name.ends_with(".template")) {
                v.extend(env_file_values(&std::fs::read_to_string(e.path()).unwrap_or_default()));
            }
        }
    }
    v.sort_by_key(|s| std::cmp::Reverse(s.len())); // longest first, so a secret containing another is removed whole
    v.dedup();
    v
}

fn env_file_values(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("export ").unwrap_or(l.trim()).split_once('='))
        .map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_string())
        .filter(|v| v.len() >= 4)
        .collect()
}

/// Long tokens mixing upper case, lower case and digits look like keys even in unknown formats.
static RANDOM_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/_\-]{32,}={0,2}").unwrap());

fn looks_random(t: &str) -> bool {
    t.chars().any(|c| c.is_ascii_uppercase()) && t.chars().any(|c| c.is_ascii_lowercase()) && t.chars().filter(|c| c.is_ascii_digit()).count() >= 3
}

/// Clean `text` for sending. Errors when something credential-like survives (fail closed).
pub fn prepare(text: &str, secrets: &[String], mask_terms: &[String]) -> Result<Outbound, String> {
    let mut redactions = 0;
    let mut out = text.to_string();
    for s in secrets {
        let n = out.matches(s.as_str()).count();
        if n > 0 {
            redactions += n;
            out = out.replace(s.as_str(), "[REDACTED]");
        }
    }
    let patterned = redact(&out);
    redactions += patterned.matches("[REDACTED").count().saturating_sub(out.matches("[REDACTED").count());
    out = patterned;

    let mut masked = Vec::new();
    for (i, term) in mask_terms.iter().filter(|t| !t.trim().is_empty()).enumerate() {
        let ph = format!("TERM_{}", i + 1);
        let re = Regex::new(&format!("(?i){}", regex::escape(term))).map_err(|e| e.to_string())?;
        if re.is_match(&out) {
            out = re.replace_all(&out, ph.as_str()).into_owned();
            masked.push((ph, term.clone()));
        }
    }
    if let Some(m) = RANDOM_TOKEN.find_iter(&out).find(|m| looks_random(m.as_str())) {
        let t = m.as_str();
        return Err(format!("refusing to send: `{}…{}` looks like a credential (add it to .env so it is removed, or rephrase)", &t[..4], &t[t.len() - 4..]));
    }
    Ok(Outbound { text: out, redactions, masked })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_values_patterns_and_masks() {
        let secrets = vec!["s3cr3t-value-xyz".to_string(), "hunter2!".to_string()];
        let text = "db password is s3cr3t-value-xyz; admin hunter2! at ExampleCorp, token: ghp_abcdefghijklmnopqrstuvwxyz0123456789 \
                    url postgres://bob:pa55@db.example.com/x";
        let o = prepare(text, &secrets, &["examplecorp".to_string()]).unwrap();
        assert!(!o.text.contains("s3cr3t") && !o.text.contains("hunter2") && !o.text.contains("ghp_") && !o.text.contains("pa55"), "{}", o.text);
        assert!(!o.text.to_lowercase().contains("examplecorp"), "{}", o.text);
        assert!(o.text.contains("TERM_1"));
        assert!(o.redactions >= 4, "{}", o.redactions);
        assert_eq!(o.unmask("Ask TERM_1 support"), "Ask examplecorp support");
    }

    #[test]
    fn unknown_random_token_blocks_sending() {
        let e = prepare("key = Zx9Qw3Er7Ty1Ui5Op2As8Df4Gh6Jk0LmNbVcXz", &[], &[]).unwrap_err();
        assert!(e.contains("looks like a credential"), "{e}");
        // ordinary code and commit hashes pass
        assert!(prepare("fn search_parallel() {} // 4649aa9c3f2b1e0d9c8b7a6f5e4d3c2b1a0f9e8d", &[], &[]).is_ok());
    }

    #[test]
    fn reads_env_files_but_not_templates() {
        let d = std::env::temp_dir().join(format!("agent-outbound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".env"), "API_TOKEN=\"tok-123456\"\nexport DB_URL=postgres://u:p@h/db\nX=1\n").unwrap();
        std::fs::write(d.join(".env.example"), "API_TOKEN=changeme-please\n").unwrap();
        let s = known_secrets(&d);
        assert!(s.contains(&"tok-123456".to_string()) && s.contains(&"postgres://u:p@h/db".to_string()));
        assert!(!s.contains(&"changeme-please".to_string()) && !s.contains(&"1".to_string()));
    }
}
