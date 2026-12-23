use super::{Ctx, truncate};
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

const MAX_GIT_OUTPUT: usize = 24_000;
const EXCLUDED_PATHS: &[&str] = &[
    ":(exclude,icase,glob)**/.env",
    ":(exclude,icase,glob)**/.env.*",
    ":(exclude,icase,glob)**/*.pem",
    ":(exclude,icase,glob)**/*.key",
    ":(exclude,icase,glob)**/*.p12",
    ":(exclude,icase,glob)**/*.pfx",
    ":(exclude,icase,glob)**/id_rsa*",
    ":(exclude,icase,glob)**/id_ed25519*",
];

pub fn available(ctx: &Ctx) -> bool {
    Command::new("git").args(["rev-parse", "--is-inside-work-tree"]).current_dir(&ctx.root).output().is_ok_and(|o| o.status.success())
}

pub fn status(ctx: &Ctx) -> Result<String> {
    let out = Command::new("git")
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .current_dir(&ctx.root)
        .output()
        .context("could not start git status")?;
    if !out.status.success() {
        bail!("git status failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let records: Vec<_> = String::from_utf8_lossy(&out.stdout).split('\0').map(str::to_owned).filter(|s| !s.is_empty()).collect();
    let mut lines = Vec::new();
    let mut i = 0;
    while i < records.len() {
        let record = &records[i];
        let xy = record.get(..2).unwrap_or("");
        let path = record.get(3..).unwrap_or("");
        let renamed = xy.contains('R') || xy.contains('C');
        let other = renamed.then(|| records.get(i + 1).map(String::as_str).unwrap_or(""));
        let other_path = other;
        if !ctx.is_denied(Path::new(path)) && other_path.is_none_or(|p| !ctx.is_denied(Path::new(p))) {
            lines.push(if let Some(other) = other { format!("{record} -> {other}") } else { record.clone() });
        }
        i += if renamed { 2 } else { 1 };
    }
    Ok(if lines.is_empty() { "Working tree clean (excluding blocked secret paths).".into() } else { lines.join("\n") })
}

pub fn diff(ctx: &Ctx, path: Option<&str>) -> Result<String> {
    let checked = if let Some(path) = path {
        let full = ctx.resolve(path)?;
        Some(full.strip_prefix(&ctx.root).context("diff path is outside project")?.to_string_lossy().replace('\\', "/"))
    } else {
        None
    };
    let has_head = Command::new("git").args(["rev-parse", "--verify", "HEAD"]).current_dir(&ctx.root).output().is_ok_and(|o| o.status.success());
    let base = if has_head { "HEAD" } else { "--cached" };
    let mut cmd = Command::new("git");
    cmd.args(["diff", "--no-ext-diff", "--no-color", "--unified=3", base, "--"]).current_dir(&ctx.root);
    if let Some(path) = checked.as_deref() {
        cmd.arg(path);
    } else {
        cmd.arg(".");
    }
    cmd.args(EXCLUDED_PATHS);
    let out = cmd.output().context("could not start git diff")?;
    if !out.status.success() {
        bail!("git diff failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut safe = String::new();
    let mut include = true;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            let path = line.split(" b/").last().unwrap_or("");
            include = !ctx.is_denied(Path::new(path));
        }
        if include {
            safe.push_str(line);
            safe.push('\n');
        }
    }
    if safe.trim().is_empty() {
        safe = "No tracked changes (excluding blocked secret paths).".into();
    }
    Ok(truncate(&safe, MAX_GIT_OUTPUT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git").args(args).current_dir(root).status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn status_and_diff_hide_denied_files() {
        let root = std::env::temp_dir().join(format!("agent-git-tool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        std::fs::write(root.join("visible.txt"), "before\n").unwrap();
        std::fs::write(root.join(".env"), "SECRET_DUMMY=before\n").unwrap();
        std::fs::create_dir_all(root.join("folder with space")).unwrap();
        std::fs::write(root.join("folder with space/.env.local.secret"), "NESTED_SECRET_DUMMY=before\n").unwrap();
        git(&root, &["add", "--all"]);
        git(&root, &["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "base"]);
        std::fs::write(root.join("visible.txt"), "after\n").unwrap();
        std::fs::write(root.join(".env"), "SECRET_DUMMY=after\n").unwrap();
        std::fs::write(root.join("folder with space/.env.local.secret"), "NESTED_SECRET_DUMMY=after\n").unwrap();
        let ctx = Ctx::new(&root, PathBuf::from("bash"), Duration::from_secs(1), 1000).unwrap();
        let status = status(&ctx).unwrap();
        assert!(status.contains("visible.txt") && !status.contains(".env"), "{status}");
        let diff = diff(&ctx, None).unwrap();
        assert!(diff.contains("visible.txt") && diff.contains("after"), "{diff}");
        assert!(!diff.contains("SECRET_DUMMY"), "{diff}");
        assert!(!diff.contains("NESTED_SECRET_DUMMY"), "{diff}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
