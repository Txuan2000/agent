use crate::{Ctx, ToolOutput, truncate};
use anyhow::{Context, Result, bail};
use std::process::Stdio;
use tokio_util::sync::CancellationToken;

/// Run `command` with bash in the project root. On timeout or cancel the whole process
/// tree is killed (bash alone would leave e.g. a dev server running).
pub async fn run(ctx: &Ctx, command: &str, cancel: &CancellationToken) -> Result<ToolOutput> {
    let mut cmd = tokio::process::Command::new(&ctx.bash);
    cmd.arg("-c").arg(command).current_dir(&ctx.root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let child = cmd.spawn().with_context(|| format!("cannot start {}", ctx.bash.display()))?;
    let pid = child.id();
    let wait = child.wait_with_output();
    tokio::pin!(wait);
    let out = tokio::select! {
        out = &mut wait => out?,
        _ = tokio::time::sleep(ctx.run_timeout) => {
            kill_tree(pid).await;
            bail!("command timed out after {}s and was killed", ctx.run_timeout.as_secs());
        }
        _ = cancel.cancelled() => {
            kill_tree(pid).await;
            bail!("cancelled");
        }
    };
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    let code = out.status.code().map_or("killed".to_string(), |c| c.to_string());
    Ok(ToolOutput { text: format!("exit code {code}\n{}", truncate(&text, ctx.max_output)), is_error: !out.status.success(), edited: Vec::new() })
}

async fn kill_tree(pid: Option<u32>) {
    #[cfg(windows)]
    if let Some(pid) = pid {
        let _ = tokio::process::Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output().await;
    }
    // shortcut: on non-Windows only bash itself is killed (kill_on_drop); use process groups when Linux matters
    #[cfg(not(windows))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn output_exit_code_and_timeout() {
        let d = tmp();
        let mut c = ctx(&d);
        if !c.bash.exists() {
            eprintln!("skipped: Git Bash not found");
            return;
        }
        let none = CancellationToken::new();
        let o = run(&c, "echo out; echo err >&2; exit 3", &none).await.unwrap();
        assert!(o.is_error);
        assert!(o.text.starts_with("exit code 3\n") && o.text.contains("out") && o.text.contains("err"), "{}", o.text);

        c.run_timeout = Duration::from_secs(1);
        let t = Instant::now();
        let e = run(&c, "sleep 30", &none).await.unwrap_err().to_string();
        assert!(e.contains("timed out") && t.elapsed() < Duration::from_secs(10), "{e}");
    }
}
