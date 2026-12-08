use std::sync::Arc;

use common::AppConfig;
use composer::Rfc5322Composer;
use queue_store::SqliteQueueStore;
use tokio::net::TcpListener;
use tracing::{info, warn};
use web_server::{build_router, env_flag, policy, AppState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,web_server=debug,tower_http=info".into()),
        )
        .init();

    let config = AppConfig::from_env();

    // The API has no user accounts; by default it is a localhost admin tool. Binding
    // it to a public interface turns it into a mail submission service, so that has
    // to be an explicit decision (and should come with WEB_AUTH_TOKEN).
    if !policy::is_loopback_bind(&config.web_bind_addr) && !env_flag("WEB_ALLOW_PUBLIC_BIND") {
        anyhow::bail!(
            "refusing to bind the web server to {}: it has no authentication unless \
             WEB_AUTH_TOKEN is set. Use a loopback address (127.0.0.1 / ::1 / localhost) \
             or set WEB_ALLOW_PUBLIC_BIND=1 to override.",
            config.web_bind_addr
        );
    }
    if !policy::is_loopback_bind(&config.web_bind_addr) {
        if std::env::var("WEB_AUTH_TOKEN").is_ok_and(|token| !token.trim().is_empty()) {
            warn!(
                bind = %config.web_bind_addr,
                "Web server is exposed on a non-loopback interface (HTTP Basic auth enabled)"
            );
        } else {
            warn!(
                bind = %config.web_bind_addr,
                "Web server is exposed on a non-loopback interface without authentication"
            );
        }
    }

    let store = SqliteQueueStore::connect(&config.database_url).await?;

    let state = AppState {
        store: Arc::new(store),
        composer: Rfc5322Composer::new(),
        policy: policy::SubmissionPolicy::from_env(&config),
        retry_lock: Arc::new(tokio::sync::Mutex::new(())),
        config: config.clone(),
    };

    let app = build_router(state);
    let listener = TcpListener::bind(&config.web_bind_addr).await?;
    info!(
        url = %format!("http://{}", config.web_bind_addr),
        "Rust SMTP Web UI & Submission API listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    info!("Web server stopped accepting connections");
    Ok(())
}

/// Resolves on Ctrl+C or `SIGTERM`, so in-flight submissions can finish instead of
/// being aborted mid-write.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
