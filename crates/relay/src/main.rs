//! agent-relay binary: see the library docs.

#[tokio::main]
async fn main() {
    let addr = std::env::var("RELAY_ADDR").unwrap_or_else(|_| "0.0.0.0:8084".into());
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("agent-relay: cannot listen on {addr}: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("agent-relay listening on http://{addr}");
    if let Err(e) = axum::serve(listener, agent_relay::app()).await {
        eprintln!("agent-relay: {e}");
        std::process::exit(1);
    }
}

