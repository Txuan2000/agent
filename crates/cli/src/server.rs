//! Starting llama-server with the tuned `[serve]` settings (used by `agent serve` and `/serve`).

use agent_core::Store;
use agent_llm::Client;
use agent_project::Project;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Server {
    pub child: tokio::process::Child,
    pub log: PathBuf,
    pub ready_secs: f64,
}

/// The command line `agent serve` would run.
pub fn command(project: &Project) -> Result<(String, Vec<String>)> {
    let s = &project.config.serve;
    let cfg = agent_project::user_config_path();
    let model = s.model.as_ref().with_context(|| format!("set `model` under [serve] in {} (`agent config --user`)", cfg.display()))?;
    anyhow::ensure!(model.exists(), "model file not found: {}", model.display());
    Ok((s.bin.clone(), s.args(model, agent_project::port_of(&project.config.server)?)))
}

/// Start llama-server and wait until it answers. `note` receives progress lines.
pub async fn start(project: &Project, force: bool, note: &mut dyn FnMut(String)) -> Result<Server> {
    let s = &project.config.serve;
    let (bin, args) = command(project)?;
    let server = &project.config.server;
    let client = Client::new(server);
    if client.health().await {
        bail!("a llama-server already answers at {server}; use it, or stop it first");
    }
    let running = running_servers(&bin);
    if running > 0 && !force {
        bail!("{running} llama-server process(es) already running. Two servers on one GPU fight for VRAM (measured ~10x slower). Stop them, or force it.");
    }
    if let (Some(dev), Some(model)) = (&s.device, &s.model)
        && let Ok(meta) = std::fs::metadata(model)
    {
        let model_mib = meta.len() / (1 << 20);
        match device_free_mib(&bin, dev) {
            Some(free) if model_mib * 10 > free * 9 => note(format!(
                "WARN model is {model_mib} MiB but {dev} has {free} MiB free: layers will spill out of VRAM and generation slows down a lot. Use a smaller quant or lower gpu_layers."
            )),
            Some(free) => note(format!("{dev}: {free} MiB free, model {model_mib} MiB")),
            None => note(format!("WARN device {dev} not found in `{bin} --list-devices`")),
        }
    }

    let log = Store::default_path().with_file_name("llama-server.log");
    let out = std::fs::File::create(&log).with_context(|| format!("cannot write {}", log.display()))?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(&args).stdout(out.try_clone()?).stderr(out).kill_on_drop(true);
    // own process group: Ctrl+C in the console cancels the agent's task, not the server
    #[cfg(windows)]
    cmd.creation_flags(0x0000_0200 | 0x0800_0000); // CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
    let mut child = cmd.spawn().with_context(|| format!("cannot start {bin}"))?;
    #[cfg(windows)]
    if let Some(pid) = child.id()
        && let Err(e) = die_with_us(pid)
    {
        note(format!("WARN {e:#}: if this window is closed abruptly, llama-server may keep running"));
    }
    let t = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("llama-server exited ({status}) while loading. Last log lines:\n{}", tail(&log, 15));
        }
        if client.health().await {
            break;
        }
        if t.elapsed() > Duration::from_secs(300) {
            bail!("llama-server not ready after 300s; log: {}", log.display());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(Server { child, log, ready_secs: t.elapsed().as_secs_f64() })
}

/// Put `pid` in a job object that kills it when this process exits for any reason (closed window,
/// killed task). Otherwise an orphaned server keeps the VRAM and the next one runs ~10x slower.
#[cfg(windows)]
fn die_with_us(pid: u32) -> Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
    // SAFETY: plain Win32 calls on handles we own; every result is checked.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        anyhow::ensure!(!job.is_null(), "CreateJobObject failed");
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        anyhow::ensure!(
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size) != 0,
            "SetInformationJobObject failed"
        );
        let proc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        anyhow::ensure!(!proc.is_null(), "OpenProcess failed");
        let ok = AssignProcessToJobObject(job, proc);
        CloseHandle(proc);
        anyhow::ensure!(ok != 0, "AssignProcessToJobObject failed");
        // the job handle stays open for our lifetime; the OS closes it when we exit, which kills the server
    }
    Ok(())
}

/// Count processes with the server's executable name.
fn running_servers(bin: &str) -> usize {
    let stem = Path::new(bin).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let out = if cfg!(windows) {
        std::process::Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {stem}.exe"), "/NH", "/FO", "CSV"]).output()
    } else {
        std::process::Command::new("pgrep").args(["-x", &stem]).output()
    };
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    text.lines().filter(|l| l.to_lowercase().contains(&stem.to_lowercase()) || (!cfg!(windows) && !l.trim().is_empty())).count()
}

/// Free memory of a device as printed by `llama-server --list-devices`:
/// `  Vulkan1: Radeon RX 5500M (4080 MiB, 3445 MiB free)`.
fn device_free_mib(bin: &str, device: &str) -> Option<u64> {
    let out = std::process::Command::new(bin).arg("--list-devices").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    parse_free_mib(&text, device)
}

fn parse_free_mib(list: &str, device: &str) -> Option<u64> {
    let line = list.lines().find(|l| l.trim_start().starts_with(&format!("{device}:")))?;
    let before = line.rsplit_once(" MiB free")?.0;
    before.rsplit([' ', '(']).next()?.parse().ok()
}

pub fn tail(path: &Path, n: usize) -> String {
    let s = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_device_free_memory() {
        let list = "Available devices:\n  Vulkan0: AMD Radeon(TM) Graphics (8133 MiB, 7726 MiB free)\n  Vulkan1: Radeon RX 5500M (4080 MiB, 3445 MiB free)\n";
        assert_eq!(super::parse_free_mib(list, "Vulkan1"), Some(3445));
        assert_eq!(super::parse_free_mib(list, "Vulkan0"), Some(7726));
        assert_eq!(super::parse_free_mib(list, "CUDA0"), None);
    }
}
