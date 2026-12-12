//! agent-relay binary: see the library docs. Configured by `relay.yml` (or `RELAY_CONFIG`).

#[tokio::main]
async fn main() {
    let (config, file) = match agent_relay::Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-relay: {e}");
            std::process::exit(1);
        }
    };
    let addr = config.addr.clone();
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("agent-relay: cannot listen on {addr}: {e}");
            std::process::exit(1);
        }
    };
    let source = file.map(|f| f.display().to_string()).unwrap_or_else(|| "defaults/environment".into());
    eprintln!("agent-relay listening on http://{addr} (config: {source})");
    if let Err(e) = axum::serve(listener, agent_relay::app_with(config)).await {
        eprintln!("agent-relay: {e}");
        std::process::exit(1);
    }
}
