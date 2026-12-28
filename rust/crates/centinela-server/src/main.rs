//! Standalone binary entrypoint for self-hosted `centinela-server`.

use centinela_server::storage::Store;
use centinela_server::{AppState, ServerConfig, build_router};
use std::env;
use std::net::SocketAddr;
use std::sync::Arc;

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[tokio::main]
async fn main() {
    let addr_str = non_empty_env("CENTINELA_SERVER_ADDR")
        .unwrap_or_else(|| "127.0.0.1:8787".to_owned());
    let addr: SocketAddr = addr_str.parse().unwrap_or_else(|err| {
        eprintln!("centinela-server: invalid CENTINELA_SERVER_ADDR ({addr_str}): {err}");
        std::process::exit(2);
    });

    let store = match non_empty_env("CENTINELA_DB_PATH") {
        Some(path) if path != ":memory:" => Store::open_file(&path).unwrap_or_else(|err| {
            eprintln!("centinela-server: failed to open sqlite db at {path}: {err}");
            std::process::exit(1);
        }),
        _ => Store::open_in_memory().unwrap_or_else(|err| {
            eprintln!("centinela-server: failed to initialize in-memory sqlite db: {err}");
            std::process::exit(1);
        }),
    };

    let config = ServerConfig {
        api_token: non_empty_env("CENTINELA_API_TOKEN"),
        webhook_secret: non_empty_env("CENTINELA_WEBHOOK_SECRET"),
    };

    let state = Arc::new(AppState::new(store, config));
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|err| {
            eprintln!("centinela-server: failed to bind {addr}: {err}");
            std::process::exit(1);
        });
    eprintln!("centinela-server listening on http://{addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .unwrap_or_else(|err| {
            eprintln!("centinela-server: server error: {err}");
            std::process::exit(1);
        });
}
