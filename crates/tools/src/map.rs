//! Repository map: every source file with its top-level definitions, so the model can pick
//! the right file without guessing names to search for.

use crate::Ctx;
use ignore::WalkBuilder;
use regex::Regex;
use std::sync::LazyLock;

const MAX_NAMES_PER_FILE: usize = 25;
const MAX_FILE_BYTES: u64 = 256 * 1024;

// shortcut: line regexes, not a parser; they miss multi-line signatures and odd formatting.
// Switch to tree-sitter tags queries if eval shows the map missing definitions.
static RUST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s{0,4}(?:pub(?:\([^)]*\))?\s+)?(?:async\s+|unsafe\s+|const\s+)*(fn|struct|enum|trait|const|static|type|mod|impl)\s*(?:<[^>]*>\s*)?([A-Za-z_][A-Za-z0-9_]*)").unwrap()
});
static PY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s{0,4}(?:async\s+)?(def|class)\s+([A-Za-z_]\w*)").unwrap());
static JS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(function\*?|class|interface|type|enum|const|let)\s+([A-Za-z_$][\w$]*)",
    )
    .unwrap()
});
static GO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(func|type|const|var)\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)").unwrap());
static JVM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*(?:(?:public|private|protected|internal|static|final|abstract|sealed|data|open)\s+)*(class|interface|enum|record|object|fun)\s+([A-Za-z_]\w*)",
    )
    .unwrap()
});

fn regex_for(ext: &str) -> Option<&'static Regex> {
    Some(match ext {
        "rs" => &RUST,
        "py" => &PY,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => &JS,
        "go" => &GO,
        "java" | "kt" | "kts" | "cs" | "scala" => &JVM,
        _ => return None,
    })
}

/// `path: kind name, kind name, ...` per source file, capped at `max_chars`.
pub fn repo_map(ctx: &Ctx, max_chars: usize) -> String {
    let mut walk = WalkBuilder::new(&ctx.root);
    walk.require_git(false).sort_by_file_path(|a, b| a.cmp(b));
    let mut out = String::new();
    let mut omitted = 0;
    for entry in walk.build().filter_map(Result::ok) {
        let path = entry.path();
        let Some(re) = path.extension().and_then(|e| e.to_str()).and_then(regex_for) else { continue };
        let rel = path.strip_prefix(&ctx.root).unwrap_or(path);
        if ctx.is_denied(rel) || entry.metadata().map_or(true, |m| m.len() > MAX_FILE_BYTES) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        let mut names: Vec<String> = text.lines().filter_map(|l| re.captures(l)).map(|c| format!("{} {}", &c[1], &c[2])).collect();
        names.dedup();
        let more = names.len().saturating_sub(MAX_NAMES_PER_FILE);
        names.truncate(MAX_NAMES_PER_FILE);
        let mut line = format!("{}: {}", ctx.rel(path), names.join(", "));
        if more > 0 {
            line.push_str(&format!(", ... (+{more})"));
        }
        if out.len() + line.len() + 1 > max_chars {
            omitted += 1;
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    if omitted > 0 {
        out.push_str(&format!("[{omitted} more files not shown; use search]\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn lists_definitions_per_language_and_respects_cap() {
        let d = tmp();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/search.rs"), "const MAX_LINES: usize = 50;\npub fn search() {}\nimpl Foo {\n    pub(crate) async fn go(&self) {}\n}\n")
            .unwrap();
        std::fs::write(d.join("app.py"), "class Shop:\n    def total(self):\n        def inner(): pass\n").unwrap();
        std::fs::write(d.join("a.ts"), "export class AppComponent {}\nexport const routes = [];\n  const local = 1;\n").unwrap();
        std::fs::write(d.join("m.go"), "func (s *S) Run() {}\ntype S struct{}\n").unwrap();
        std::fs::write(d.join("notes.txt"), "fn nope() {}\n").unwrap();
        std::fs::write(d.join(".env"), "").unwrap();
        let c = ctx(&d);
        let m = repo_map(&c, 10_000);
        assert!(m.contains("src/search.rs: const MAX_LINES, fn search, impl Foo, fn go"), "{m}");
        assert!(m.contains("app.py: class Shop, def total\n"), "{m}");
        assert!(m.contains("a.ts: class AppComponent, const routes\n"), "{m}");
        assert!(m.contains("m.go: func Run, type S"), "{m}");
        assert!(!m.contains("notes.txt") && !m.contains(".env"));
        let small = repo_map(&c, 60);
        assert!(small.contains("more files not shown"), "{small}");
    }
}
