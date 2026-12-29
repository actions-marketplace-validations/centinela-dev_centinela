//! Standalone binary entrypoint for self-hosted `centinela-server`.

use centinela_server::oidc::{GithubJwks, OidcVerifier};
use centinela_server::startup::{resolve_api_token, resolve_db_path, resolve_oidc};
use centinela_server::storage::Store;
use centinela_server::{AppState, ServerConfig, build_router};
use std::env;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// Below Docker's 10 s stop timeout, so a stalled client cannot turn a stop into a SIGKILL.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn install_shutdown_signal() -> impl std::future::Future<Output = ()> {
    #[cfg(unix)]
    let sigterm = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(stream) => Some(stream),
        Err(err) => {
            eprintln!("centinela-server: failed to install SIGTERM handler: {err}");
            None
        }
    };

    async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        #[cfg(unix)]
        let terminate = async move {
            if let Some(mut stream) = sigterm {
                stream.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            () = ctrl_c => {}
            () = terminate => {}
        }
    }
}

#[tokio::main]
async fn main() {
    let addr_str = non_empty_env("CENTINELA_SERVER_ADDR")
        .unwrap_or_else(|| "127.0.0.1:8787".to_owned());
    let addr: SocketAddr = addr_str.parse().unwrap_or_else(|err| {
        eprintln!("centinela-server: invalid CENTINELA_SERVER_ADDR ({addr_str}): {err}");
        std::process::exit(2);
    });

    // Lossy, so a value that is not UTF-8 counts as set and never as missing.
    let lossy_env = |key: &str| env::var_os(key).map(|v| v.to_string_lossy().into_owned());
    let refuse = |err: String| -> ! {
        eprintln!("centinela-server: {err}");
        std::process::exit(2);
    };
    let oidc = resolve_oidc(
        lossy_env("CENTINELA_OIDC_OWNER_IDS").as_deref(),
        lossy_env("CENTINELA_PUBLIC_URL").as_deref(),
    )
    .unwrap_or_else(|err| refuse(err));
    let raw_token = lossy_env("CENTINELA_API_TOKEN");
    let api_token = resolve_api_token(raw_token.as_deref(), addr, oidc.is_some())
        .unwrap_or_else(|err| refuse(err));
    if let Some(settings) = &oidc {
        eprintln!("centinela-server: accepting GitHub OIDC tokens for {}", settings.audience);
    }
    match (&api_token, &oidc) {
        (None, None) => eprintln!("centinela-server: warning: CENTINELA_API_TOKEN is not set; any local process can use the API"),
        (None, Some(_)) => eprintln!("centinela-server: warning: CENTINELA_API_TOKEN is not set; only POST /v1/events is available"),
        _ => {}
    }

    let store = match resolve_db_path(env::var_os("CENTINELA_DB_PATH")) {
        Some(path) => {
            let store = Store::open_file(&path).unwrap_or_else(|err| {
                eprintln!("centinela-server: failed to open sqlite db at {}: {err}", path.display());
                std::process::exit(1);
            });
            eprintln!("centinela-server: storing events in {}", path.display());
            store
        }
        None => {
            eprintln!("centinela-server: warning: in-memory storage, events are lost on restart");
            Store::open_in_memory().unwrap_or_else(|err| {
                eprintln!("centinela-server: failed to initialize in-memory sqlite db: {err}");
                std::process::exit(1);
            })
        }
    };

    let config = ServerConfig {
        api_token,
        webhook_secret: non_empty_env("CENTINELA_WEBHOOK_SECRET"),
    };

    let mut state = AppState::new(store, config);
    if let Some(settings) = oidc {
        let source = GithubJwks::new().unwrap_or_else(|err| refuse(err));
        state = state.with_oidc(OidcVerifier::new(settings, source));
    }
    let state = Arc::new(state);
    let app = build_router(state);

    // Install SIGTERM before binding the socket so an immediate shutdown signal cannot race startup.
    let shutdown = install_shutdown_signal();

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|err| {
            eprintln!("centinela-server: failed to bind {addr}: {err}");
            std::process::exit(1);
        });
    eprintln!("centinela-server listening on http://{addr}");

    let (signalled, draining) = tokio::sync::oneshot::channel();
    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
        shutdown.await;
        let _ = signalled.send(());
    });
    tokio::select! {
        served = serve => {
            if let Err(err) = served {
                eprintln!("centinela-server: server error: {err}");
                std::process::exit(1);
            }
        }
        // Returning drops the open connections and closes the database.
        () = async {
            let _ = draining.await;
            tokio::time::sleep(DRAIN_TIMEOUT).await;
        } => eprintln!("centinela-server: closing connections still open after {DRAIN_TIMEOUT:?}"),
    }
}
