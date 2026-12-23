//! Skills and custom commands in Claude Code's layout, so one set of files serves both tools:
//! `.claude/skills/<name>/SKILL.md` and `.claude/commands/<name>.md`, in the repo and in the
//! user's home (`~/.claude/...`). The user runs one with `/<name> [arguments]`.
//! shortcut: user-invoked only; Claude also lets the model pick skills by description, which costs
//! context the 4B model can't spare at 16K. Add a tool for it if a bigger model or context arrives.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    /// The skill's folder (for supporting files it mentions).
    pub dir: PathBuf,
}

/// Longest skill body sent as a task: the whole conversation has ~12K tokens.
const MAX_BODY: usize = 12_000;

/// Repo skills first, so they win over the user's skills with the same name.
pub fn discover(root: &Path) -> Vec<Skill> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let mut out = vec![Skill {
        name: "read-all".into(),
        description: "Enable read-only access to any path on the project drive for this session; secret files stay blocked.".into(),
        body: String::new(),
        dir: PathBuf::new(),
    }];
    for base in std::iter::once(root.join(".claude")).chain(home.map(|h| h.join(".claude"))) {
        let mut found = Vec::new();
        for e in std::fs::read_dir(base.join("skills")).into_iter().flatten().flatten() {
            let file = e.path().join("SKILL.md");
            if let Some(s) = load(&file, &e.file_name().to_string_lossy()) {
                found.push(s);
            }
        }
        for e in std::fs::read_dir(base.join("commands")).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "md")
                && let Some(s) = load(&p, &p.file_stem().unwrap_or_default().to_string_lossy())
            {
                found.push(s);
            }
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        for s in found {
            if !out.iter().any(|o| o.name == s.name) {
                out.push(s);
            }
        }
    }
    out
}

fn load(file: &Path, default_name: &str) -> Option<Skill> {
    let text = std::fs::read_to_string(file).ok()?;
    let (meta, body) = split_frontmatter(&text);
    let field = |k: &str| field(meta, k);
    let body = body.trim().to_string();
    let description =
        field("description").filter(|d| !d.is_empty()).unwrap_or_else(|| body.lines().next().unwrap_or("").trim_start_matches('#').trim().to_string());
    Some(Skill {
        name: field("name").filter(|n| !n.is_empty()).unwrap_or_else(|| default_name.to_string()),
        description,
        body,
        dir: file.parent()?.to_path_buf(),
    })
}

/// A top-level `key: value` from YAML frontmatter, including folded `key: >` / `key: |` blocks.
/// shortcut: no full YAML (lists, nested maps are ignored); only name and description are needed.
fn field(meta: &str, key: &str) -> Option<String> {
    let mut lines = meta.lines();
    while let Some(l) = lines.next() {
        let Some(v) = l.strip_prefix(key).and_then(|r| r.strip_prefix(':')) else { continue };
        let v = v.trim();
        if matches!(v, ">" | "|" | ">-" | "|-") {
            let block: Vec<&str> = lines.take_while(|l| l.starts_with([' ', '\t']) || l.trim().is_empty()).map(str::trim).filter(|l| !l.is_empty()).collect();
            return Some(block.join(" "));
        }
        return Some(v.trim_matches(['"', '\'']).to_string());
    }
    None
}

/// (frontmatter, rest); no frontmatter gives ("", text).
fn split_frontmatter(text: &str) -> (&str, &str) {
    let t = text.trim_start_matches('\u{feff}');
    if let Some(rest) = t.strip_prefix("---").filter(|r| r.starts_with(['\n', '\r'])) {
        if let Some(end) = rest.find("\n---") {
            let after = &rest[end + 4..];
            return (&rest[..end], after.split_once('\n').map_or("", |(_, b)| b));
        }
    }
    ("", t)
}

/// The task text for `/<name> args`, Claude-style: `$ARGUMENTS` is replaced, or the arguments are
/// appended when the skill doesn't mention them.
pub fn task(skill: &Skill, args: &str) -> Result<String, String> {
    if skill.body.len() > MAX_BODY {
        return Err(format!("skill {} is {} characters; at most {MAX_BODY} fit in the model's context", skill.name, skill.body.len()));
    }
    let mut body = if skill.body.contains("$ARGUMENTS") { skill.body.replace("$ARGUMENTS", args) } else { skill.body.clone() };
    if !skill.body.contains("$ARGUMENTS") && !args.is_empty() {
        body.push_str(&format!("\n\nARGUMENTS: {args}"));
    }
    Ok(format!("Base directory for this skill: {}\n\n{body}", skill.dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_claude_skills_and_commands_and_expands_arguments() {
        let root = std::env::temp_dir().join(format!("agent-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".claude/skills/fix-issue")).unwrap();
        std::fs::create_dir_all(root.join(".claude/commands")).unwrap();
        std::fs::write(
            root.join(".claude/skills/fix-issue/SKILL.md"),
            "---\nname: fix-issue\ndescription: \"Fix a GitHub issue\"\n---\n\nFix issue $ARGUMENTS, then run the tests.\n",
        )
        .unwrap();
        std::fs::write(root.join(".claude/commands/translate.md"), "# Translate messages to Vietnamese\nTranslate the user-facing messages.\n").unwrap();

        let skills = discover(&root);
        let fix = skills.iter().find(|s| s.name == "fix-issue").unwrap();
        assert_eq!(fix.description, "Fix a GitHub issue");
        assert_eq!(fix.body, "Fix issue $ARGUMENTS, then run the tests.");
        let t = task(fix, "#42").unwrap();
        assert!(t.ends_with("Fix issue #42, then run the tests."), "{t}");
        assert!(t.starts_with("Base directory for this skill: "));

        let tr = skills.iter().find(|s| s.name == "translate").unwrap();
        assert_eq!(tr.description, "Translate messages to Vietnamese"); // no frontmatter: first line
        assert!(task(tr, "src/").unwrap().ends_with("\n\nARGUMENTS: src/"));
        assert!(task(tr, "").unwrap().ends_with("Translate the user-facing messages."));

        assert_eq!(field("name: x\ndescription: >\n  Fold this\n  text.\nother: 1\n", "description").as_deref(), Some("Fold this text."));
        assert_eq!(field("description: 'quoted'\n", "description").as_deref(), Some("quoted"));

        let big = Skill { body: "x".repeat(MAX_BODY + 1), ..fix.clone() };
        assert!(task(&big, "").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
