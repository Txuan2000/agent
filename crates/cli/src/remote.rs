//! `/rc`: remote control from a phone. Events go to the terminal and to the phones; approvals
//! go to the phone while one is connected (see `agent-rc` for the transport).

use crate::ui::Term;
use agent_core::{AdvisorRequest, Delta, Event, ToolCall, Ui};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

pub struct RemoteUi<'a> {
    pub term: &'a mut Term,
    pub rc: Arc<agent_rc::Rc>,
    /// The task came from the phone: nobody may be watching the terminal.
    pub remote_task: bool,
}

impl RemoteUi<'_> {
    /// Ask the phone; `None` when no phone is connected.
    fn ask_phone(&self, request: serde_json::Value) -> Option<bool> {
        if self.rc.phones() == 0 {
            return None;
        }
        let rc = self.rc.clone();
        // the agent loop runs on a tokio worker: waiting for a person must not stall the runtime
        Some(tokio::task::block_in_place(|| rc.ask(request)).unwrap_or(false))
    }
}

impl Ui for RemoteUi<'_> {
    fn event(&mut self, e: &Event) {
        self.term.event(e);
        if let Ok(mut v) = serde_json::to_value(e) {
            // the phone needs the diff, not the whole old file; keep messages small
            if let Some(o) = v.as_object_mut() {
                o.remove("before");
                for val in o.values_mut() {
                    if let Some(t) = val.as_str().filter(|t| t.len() > 6000) {
                        *val = json!(agent_tools::truncate(t, 6000));
                    }
                }
            }
            self.rc.publish(&v);
        }
    }

    fn delta(&mut self, d: Delta<'_>) {
        self.term.delta(d);
    }

    fn busy(&mut self, what: Option<&str>) {
        self.term.busy(what);
        self.rc.publish_transient(&json!({ "kind": "busy", "what": what }));
    }

    fn approve(&mut self, call: &ToolCall) -> bool {
        let ToolCall::Run { command } = call else { return true };
        if self.term.yes {
            return true;
        }
        match self.ask_phone(json!({ "what": "run", "command": command })) {
            Some(ok) => {
                eprintln!("  {}", crate::ui::dim(&format!("phone {} `{command}`", if ok { "allowed" } else { "denied" })));
                ok
            }
            // a phone task with no phone left: do not wait for a terminal nobody watches
            None if self.remote_task => false,
            None => self.term.approve(call),
        }
    }

    fn advise(&mut self, req: &AdvisorRequest) -> Option<String> {
        let advisor = self.term.advisors.first().map(|(l, _)| l.clone()).unwrap_or_else(|| "(no advisor installed)".into());
        let request = json!({ "what": "advice", "advisor": advisor, "reason": req.reason, "text": req.outbound.text });
        match self.ask_phone(request) {
            Some(true) => self.term.send_advice(&req.outbound.text),
            Some(false) => None,
            None if self.remote_task => None,
            None => self.term.advise(req),
        }
    }
}

/// Where the QR page is written: the user's agent folder, deleted by `/rc stop`.
pub fn qr_path() -> PathBuf {
    agent_core::Store::default_path().with_file_name("rc-qr.html")
}

/// Opens a file in the default browser.
/// `AGENT_RC_NO_BROWSER=1` skips it (headless machines, tests).
pub fn open_in_browser(path: &std::path::Path) -> std::io::Result<()> {
    if std::env::var_os("AGENT_RC_NO_BROWSER").is_some() {
        return Ok(());
    }
    let p = path.to_string_lossy().to_string();
    let mut c = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", &p]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(&p);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&p);
        c
    };
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map(|_| ())
}
