//! Lessons learned from reviewed fixes, kept in `.agent/lessons.md` (one `- ` bullet each, plain
//! Markdown the user can edit). A task gets the few lessons sharing the most words with it, so the
//! 4B model starts with what an earlier review taught instead of repeating the mistake.

use std::path::{Path, PathBuf};

/// Lessons put in front of one task, and the longest lesson kept: the context is ~12K tokens.
pub const MAX_PER_TASK: usize = 3;
const MAX_CHARS: usize = 300;

pub fn path(root: &Path) -> PathBuf {
    root.join(".agent").join("lessons.md")
}

pub fn load(root: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path(root)).unwrap_or_default();
    text.lines().filter_map(|l| l.trim().strip_prefix("- ")).map(|l| l.trim().chars().take(MAX_CHARS).collect()).filter(|l: &String| !l.is_empty()).collect()
}

/// Words that say what a task is about: 4+ letters, lower case.
fn words(s: &str) -> Vec<String> {
    let mut w: Vec<String> = s.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 4).map(str::to_lowercase).collect();
    w.sort();
    w.dedup();
    w
}

/// Lessons sharing at least 2 telling words with `task`, most shared first. A word found in more
/// than half of 3+ lessons tells nothing ("file", "ripgrep" matched every task in the first try).
pub fn relevant(lessons: &[String], task: &str) -> Vec<String> {
    let per_lesson: Vec<Vec<String>> = lessons.iter().map(|l| words(l)).collect();
    let common = |w: &String| per_lesson.len() >= 3 && per_lesson.iter().filter(|ws| ws.contains(w)).count() * 2 > per_lesson.len();
    let want: Vec<String> = words(task).into_iter().filter(|w| !common(w)).collect();
    let mut scored: Vec<(usize, &String)> = lessons
        .iter()
        .zip(&per_lesson)
        .map(|(l, have)| (want.iter().filter(|w| have.contains(w)).count(), l))
        .filter(|(n, _)| *n >= 2)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0)); // stable: older lessons first on ties
    scored.into_iter().take(MAX_PER_TASK).map(|(_, l)| l.clone()).collect()
}

/// Append a lesson, tagged with the task it came from (whose words also help match later tasks).
pub fn append(root: &Path, lesson: &str, task: &str) -> std::io::Result<()> {
    let p = path(root);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = std::fs::read_to_string(&p).unwrap_or_else(|_| "# Lessons from reviewed fixes (one per line; edit freely)\n\n".into());
    let task: String = task.lines().next().unwrap_or("").chars().take(80).collect();
    let lesson = lesson.replace('\n', " ");
    text.push_str(&format!("- {} (from: {task})\n", lesson.trim()));
    std::fs::write(p, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_and_picks_lessons_by_shared_words() {
        let root = std::env::temp_dir().join(format!("agent-lessons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert!(load(&root).is_empty());
        append(&root, "File type globs live in crates/ignore/src/default_types.rs; add to the existing type's list.", "Thêm Pipfile vào loại file toml").unwrap();
        append(&root, "User-facing warnings are printed from crates/core/main.rs.", "Dịch cảnh báo").unwrap();
        let all = load(&root);
        assert_eq!(all.len(), 2);
        assert!(all[0].ends_with("(from: Thêm Pipfile vào loại file toml)"), "{}", all[0]);
        // "loại" and "file" are shared with the first lesson's source task, nothing with the second
        assert_eq!(relevant(&all, "Thêm *.tofu vào loại file tf mặc định"), vec![all[0].clone()]);
        assert!(relevant(&all, "Tăng bộ đệm lên 256 KB").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
