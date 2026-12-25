//! The `tapedeck` binary: what only a process does. Everything else is in
//! the library (`lib.rs`).

// musl only: the container image's static build. See the comment on the
// dependency in Cargo.toml; glibc builds keep the system allocator.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use tapedeck::Config;
use tracing::info;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `tapedeck openapi` prints this build's API description and exits,
    // before any configuration is read — it needs none, and regenerating the
    // committed `openapi.yaml` should not require a database.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match args.first().map(String::as_str) {
        Some("openapi") => {
            print!("{}", tapedeck::openapi_yaml());
            return Ok(());
        }
        // Settings file chores (#142), before anything starts.
        Some("init-config") => Some(tapedeck::config::cli::init_config(&args[1..])),
        Some("config") => Some(tapedeck::config::cli::config(&args[1..])),
        // Moving and backing up a whole instance (#193).
        Some("migrate-db") => {
            Some(runtime()?.block_on(tapedeck::config::cli::migrate_db(&args[1..])))
        }
        // The way back in when a sign-in provider is gone (#96).
        Some("recover-admin") => {
            Some(runtime()?.block_on(tapedeck::config::cli::recover_admin(&args[1..])))
        }
        Some("archive") => Some(runtime()?.block_on(tapedeck::config::cli::archive(&args[1..]))),
        _ => None,
    };
    if let Some(result) = cli {
        if let Err(e) = result {
            // A CLI subcommand's own error, before logging exists.
            // nosemgrep: opengrep.print-outside-tests
            eprintln!("{e}");
            std::process::exit(2);
        }
        return Ok(());
    }

    // `.env` is loaded inside, after the environment it adds to is recorded.
    let config = Config::load().map_err(|e| format!("configuration: {e}"))?;
    // Before the runtime: a thread takes its arena when it first allocates.
    limit_malloc_arenas(config.server.malloc_arenas);
    runtime()?.block_on(serve(config))
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()
}

/// glibc gives each thread its own heap, up to eight per core, and each keeps
/// what is freed in it: whole-history reads left hundreds of MB behind (#195).
/// 0 leaves glibc to it. Other C libraries have no such setting.
fn limit_malloc_arenas(arenas: u16) {
    #[cfg(target_env = "gnu")]
    if arenas > 0 {
        // SAFETY: sets one of malloc's own parameters; no other thread runs yet.
        unsafe { libc::mallopt(libc::M_ARENA_MAX, arenas.into()) };
    }
    #[cfg(not(target_env = "gnu"))]
    let _ = arenas;
}

async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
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
