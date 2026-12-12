//! Minimal agent side for end-to-end tests of the web UI: `cargo run -p agent-rc --example demo -- http://127.0.0.1:8791`.
//! Prints `TOKEN <token>`, then answers every task from the phone with a few agent-like events.
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let relay = std::env::args().nth(1).unwrap_or_else(|| "http://127.0.0.1:8791".into());
    let (rc, mut commands) = agent_rc::Rc::start(&relay, &[], || println!("CANCEL")).await?;
    let rc = Arc::new(rc);
    println!("TOKEN {}", rc.token);
    rc.publish(&json!({ "kind": "start", "task": "demo backlog task" }));
    rc.set_models(&["Qwen3.5-4B".into(), "Qwen2.5-Coder-3B".into()], "Qwen3.5-4B");
    let r = rc.clone();
    tokio::spawn(async move {
        while let Some(c) = commands.recv().await {
            println!("COMMAND {c:?}");
            let agent_rc::Command::Model(m) = c;
            {
                r.set_models(&["Qwen3.5-4B".into(), "Qwen2.5-Coder-3B".into()], &m);
            }
        }
    });
    let r = rc.clone();
    tokio::spawn(async move {
        let mut last = String::new();
        loop {
            let s = r.status();
            if s != last {
                println!("STATUS {s}");
                last = s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    });
    loop {
        let task = rc.next_task().await;
        println!("TASK {task}");
        rc.publish(&json!({ "kind": "start", "task": task }));
        rc.publish(&json!({ "kind": "edited", "path": "calc.py", "diff": "--- calc.py\n+++ calc.py\n-    return a - b\n+    return a + b" }));
        let r = rc.clone();
        let ok = tokio::task::spawn_blocking(move || r.ask(json!({ "what": "run", "command": "cargo test" }))).await?;
        println!("APPROVAL {ok:?}");
        rc.publish(&json!({ "kind": "done", "summary": format!("handled: {task}") }));
        rc.publish(&json!({ "kind": "idle", "outcome": "done" }));
    }
}
