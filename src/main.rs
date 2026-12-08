//! The `tapedeck` binary: what only a process does. Everything else is in
//! the library (`lib.rs`).

// musl only: the container image's static build. See the comment on the
// dependency in Cargo.toml; glibc builds keep the system allocator.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use tapedeck::Config;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `tapedeck openapi` prints this build's API description and exits,
    // before any configuration is read — it needs none, and regenerating the
    // committed `openapi.yaml` should not require a database.
    if std::env::args().nth(1).as_deref() == Some("openapi") {
        print!("{}", tapedeck::openapi_yaml());
        return Ok(());
    }

    dotenv::dotenv().ok();
    let config = Config::load();
    let log_handle = tapedeck::init_process(&config)?;
    let app = tapedeck::build(&config, log_handle).await?;
    app.run(shutdown_signal()).await;

    // An operator-requested restart exits **non-zero**, and that is
    // load-bearing rather than cosmetic: `deploy/tapedeck-user.service` is
    // `Restart=on-failure`, so a clean exit would stop the service and the
    // Restart button would be a very convincing off switch. Everything above
    // has already drained, so nothing is cut short by this.
    if tapedeck::restart_requested() {
        info!("🔁 Drained — exiting {} so the supervisor restarts us", tapedeck::RESTART_EXIT_CODE);
        std::process::exit(tapedeck::RESTART_EXIT_CODE);
    }

    info!("👋 Shut down cleanly");
    Ok(())
}

/// Resolves on Ctrl-C or (Unix) SIGTERM — the trigger for the server's graceful
/// drain, which then stops the engine.
async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async {
        let _ = signal::ctrl_c().await;
    };
    // An admin pressing Restart is a third way to arrive here, and it goes
    // through the *same* drain as a signal rather than exiting on the spot —
    // the point of the button is that it is gentler than the SIGKILL somebody
    // reaches for otherwise, not faster.
    let requested = async {
        tapedeck::restart_notify().notified().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = requested => {},
    }
    info!("🛑 Shutdown signal received, draining…");
}
