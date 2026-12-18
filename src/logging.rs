use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{
    layer::SubscriberExt, reload, util::SubscriberInitExt, EnvFilter, Registry,
};

/// The libraries that turn a bare `debug` into a wall of connection
/// bookkeeping, and the level each is held at when only a level is asked for.
/// #106's log was mostly hyper's pool and rustls' handshakes around a handful
/// of Tapedeck's own lines.
const QUIET_DEPENDENCIES: &str =
    "hyper=info,hyper_util=info,h2=info,reqwest=info,rustls=info,sqlx=warn";

/// A filter directive as `RUST_LOG` or the level picker gives it. A bare level
/// (`debug`, `TRACE`) is Tapedeck at that level with the noisy libraries
/// above held back; anything else (`debug,hyper=trace`, `tapedeck=trace`) is
/// a directive someone wrote on purpose and is used as given.
pub fn expand_directive(level: &str) -> String {
    let l = level.trim().to_ascii_lowercase();
    match l.as_str() {
        "trace" | "debug" => format!("{l},{QUIET_DEPENDENCIES}"),
        _ => level.trim().to_string(),
    }
}

/// The inverse, for showing the level back: `debug,hyper=info,…` is `debug`.
/// Compared as a set, since `EnvFilter` prints its directives in its own
/// order.
fn collapse_directive(directive: &str) -> String {
    let parts: std::collections::BTreeSet<&str> = directive.split(',').map(str::trim).collect();
    let quiet: std::collections::BTreeSet<&str> = QUIET_DEPENDENCIES.split(',').collect();
    let rest: Vec<&str> = parts.difference(&quiet).copied().collect();
    match rest.as_slice() {
        [level] if quiet.is_subset(&parts) && !level.contains('=') => level.to_string(),
        _ => directive.to_string(),
    }
}

/// Shared handle for runtime log level control.
///
/// Wraps the live `reload::Handle` for the subscriber's `EnvFilter`, so
/// swapping the level here actually takes effect on the running subscriber.
#[derive(Clone)]
pub struct LogLevelHandle {
    filter: reload::Handle<EnvFilter, Registry>,
    // Only for a detached handle: the filter layer it reloads, kept alive
    // here because no subscriber owns it. A handle whose layer has been
    // dropped answers every call with an error.
    _detached: Option<std::sync::Arc<reload::Layer<EnvFilter, Registry>>>,
}

/// A level or directive as a filter, or why it isn't one: a bare level
/// (`debug`, in any case, which also quiets the noisy dependencies) or any
/// `EnvFilter` directive. Shared by the live switch and a save to
/// `tapedeck.kdl`, so neither takes what the other would refuse.
pub fn check_level(level: &str) -> Result<EnvFilter, String> {
    let trimmed = level.trim();
    if trimmed.is_empty() {
        return Err("Invalid log level: empty".to_string());
    }
    // `EnvFilter` reads a bare word as a target ("loud" = everything
    // from a module named loud), so a typo of a level would be taken
    // and silence everything else. A part without `=` must be a level.
    const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];
    if let Some(bad) = trimmed
        .split(',')
        .map(str::trim)
        .find(|p| !p.contains('=') && !LEVELS.contains(&p.to_ascii_lowercase().as_str()))
    {
        return Err(format!(
            "Invalid log level {bad:?}: a part without `=` must be one of trace, debug, info, warn, error, off"
        ));
    }
    EnvFilter::try_new(expand_directive(trimmed))
        .map_err(|e| format!("Invalid log level {trimmed:?}: {e}"))
}

impl LogLevelHandle {
    /// A handle on a filter no subscriber reads: reloading it works and
    /// changes nothing. For building the app in a test, where the global
    /// subscriber is installed once per process or not at all.
    pub fn detached(level: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let (layer, filter) =
            reload::Layer::<EnvFilter, Registry>::new(EnvFilter::try_new(expand_directive(level))?);
        Ok(Self { filter, _detached: Some(std::sync::Arc::new(layer)) })
    }

    /// Update the filter at runtime: a bare level (`debug`, in any case,
    /// which also quiets the noisy dependencies) or any `EnvFilter`
    /// directive, such as `tapedeck::lyrics=debug,info`. A directive that
    /// does not parse is refused with the parser's own message and the live
    /// filter is left as it was.
    pub fn set_level(&self, level: &str) -> Result<(), String> {
        let filter = check_level(level)?;
        self.filter.reload(filter).map_err(|e| format!("Failed to apply log level: {}", e))
    }

    /// Get the current log level
    pub fn get_level(&self) -> String {
        self.filter
            .with_current(|f| collapse_directive(&f.to_string()))
            .unwrap_or_else(|_| "unknown".to_string())
    }
}

/// Initialize logging with file output and runtime level control
///
/// # Arguments
/// * `log_dir` - Directory for log files (default: "./logs")
/// * `enable_file_logging` - Whether to write logs to files
/// * `enable_console` - Whether to write logs to stdout/stderr
/// * `level` - Initial filter directive (e.g. "info", "tapedeck=debug")
///
/// # Returns
/// A handle to control log levels at runtime
pub fn init_logging(
    log_dir: Option<&str>,
    enable_file_logging: bool,
    enable_console: bool,
    level: &str,
) -> Result<LogLevelHandle, Box<dyn std::error::Error>> {
    let (filter_layer, reload_handle) =
        reload::Layer::<EnvFilter, Registry>::new(EnvFilter::try_new(expand_directive(level))?);

    let handle = LogLevelHandle { filter: reload_handle, _detached: None };

    // The filter layer must be part of the subscriber, otherwise every event
    // is emitted regardless of level and runtime reloads do nothing.
    let subscriber = Registry::default().with(filter_layer);

    // Console layer
    if enable_console {
        let console_layer = tracing_subscriber::fmt::layer()
            .with_target(false)
            .with_thread_ids(false)
            .with_file(false)
            .with_line_number(false)
            .compact();

        let subscriber = subscriber.with(console_layer);

        // File layer (if enabled)
        if enable_file_logging {
            let log_path = log_dir.unwrap_or("./logs");
            std::fs::create_dir_all(log_path)?;

            let file_appender = RollingFileAppender::builder()
                .rotation(Rotation::DAILY)
                .filename_prefix("tapedeck")
                .filename_suffix("log")
                .max_log_files(7) // Keep 7 days of logs
                .build(log_path)?;

            let file_layer = tracing_subscriber::fmt::layer()
                .with_writer(file_appender)
                .with_ansi(false) // No color codes in files
                .with_target(true)
                .with_thread_ids(true)
                .with_file(true)
                .with_line_number(true);

            subscriber.with(file_layer).init();
        } else {
            subscriber.init();
        }
    } else if enable_file_logging {
        // File only, no console
        let log_path = log_dir.unwrap_or("./logs");
        std::fs::create_dir_all(log_path)?;

        let file_appender = RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix("tapedeck")
            .filename_suffix("log")
            .max_log_files(7)
            .build(log_path)?;

        let file_layer = tracing_subscriber::fmt::layer()
            .with_writer(file_appender)
            .with_ansi(false)
            .with_target(true)
            .with_thread_ids(true)
            .with_file(true)
            .with_line_number(true);

        subscriber.with(file_layer).init();
    }

    Ok(handle)
}

/// Render an error together with everything that caused it.
///
/// **This function exists because of 2026-08-27.** Two days of logs said, 11,819
/// times:
///
/// ```text
/// error sending request for url (https://musicbrainz.org/ws/2/recording?...)
/// ```
///
/// which is the bare `Display` of a `reqwest::Error`, and is the *same string*
/// for a DNS failure, a refused connection, a connect timeout and a TLS
/// handshake the peer cut off. It was the last of those, and finding that out
/// took four rounds of network archaeology on a live Raspberry Pi. The cause
/// chain — `unexpected eof while reading` — was hanging off the error the whole
/// time and was never printed, because every call site formatted with `{}`.
///
/// So: when logging an error that crossed a network, use this. The rule is not
/// "log more", it is that **the top-level message of a transport error names
/// the operation and never the fault**.
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    // Bounded: a cause chain is a handful of links, and a cycle would otherwise
    // hang the logger — which is a worse outage than the one being logged.
    for _ in 0..8 {
        let Some(cause) = source else { break };
        let text = cause.to_string();
        // Chains commonly restate the layer above them verbatim; repeating it
        // makes the line longer without making it say more.
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

/// A read that is one optional part of a larger answer, such as the trend on
/// an artist page or the loved flag beside a note.
///
/// `Ok(v)` becomes `Some(v)`. An error is logged at WARN, with its cause chain
/// and `what` naming the part that failed, and becomes `None`, so the caller
/// still decides what the missing part looks like (`.unwrap_or_default()`,
/// `.flatten()`, …) while the failure is no longer silent.
//
// Since 2026-11-15. 147 handler reads turned an error into an empty section
// with nothing logged (`.await.unwrap_or_default()` and friends), which is how
// artist_trend's SQLite-only `strftime` showed every Postgres user an artist
// page with no trend and no trace of why. A read the response is *about*
// should answer 500 instead (`server::read_failed`); this is only for the
// parts a page can honestly do without. Opengrep's
// `db-read-error-becomes-empty` rule keeps the bare forms out.
pub trait OrWarn<T> {
    fn or_warn(self, what: &str) -> Option<T>;
}

impl<T, E: std::error::Error + 'static> OrWarn<T> for Result<T, E> {
    fn or_warn(self, what: &str) -> Option<T> {
        match self {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("{what}: {}", error_chain(&e));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// A bare level holds the noisy libraries back and reads back as itself;
    /// a written directive is left alone (#106).
    #[test]
    fn a_bare_level_is_quiet_about_the_libraries() {
        let d = super::expand_directive("DEBUG");
        assert!(
            d.starts_with("debug,") && d.contains("hyper=info") && d.contains("sqlx=warn"),
            "{d}"
        );
        assert_eq!(super::expand_directive("info"), "info");
        assert_eq!(super::expand_directive("debug,hyper=trace"), "debug,hyper=trace");
        assert_eq!(super::expand_directive("tapedeck=trace"), "tapedeck=trace");
        for level in ["trace", "debug"] {
            let f = tracing_subscriber::EnvFilter::try_new(super::expand_directive(level)).unwrap();
            assert_eq!(super::collapse_directive(&f.to_string()), level, "{f}");
        }
    }

    use super::*;

    /// #109: the per-target form the API documents is applied, bare levels
    /// still work in any case, and a typo is refused rather than read as a
    /// target that silences everything else.
    #[test]
    fn set_level_takes_directives_and_refuses_typos() {
        let h = LogLevelHandle::detached("info").unwrap();
        h.set_level("tapedeck=debug,info").unwrap();
        let now = h.get_level();
        assert!(now.contains("tapedeck=debug") && now.contains("info"), "{now}");
        h.set_level("WARN").unwrap();
        assert_eq!(h.get_level(), "warn");
        h.set_level("DEBUG").unwrap();
        assert_eq!(h.get_level(), "debug");
        for bad in ["loud", "", "tapedeck=debug,verbose", "tapedeck=loudest"] {
            assert!(h.set_level(bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(h.get_level(), "debug", "a refusal leaves the filter alone");
    }

    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);
    impl std::fmt::Display for Layer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Layer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|l| l as &(dyn std::error::Error + 'static))
        }
    }

    /// The whole point. `reqwest` says "error sending request for url (…)" for
    /// every transport fault there is; the answer to *which* one is one link
    /// down, and on 2026-08-27 it was the difference between chasing DNS for an
    /// afternoon and reading "unexpected eof" once.
    #[test]
    fn the_cause_is_printed_and_not_only_the_symptom() {
        let e = Layer(
            "error sending request for url (https://musicbrainz.org/ws/2/recording)",
            Some(Box::new(Layer("unexpected eof while reading", None))),
        );
        let s = error_chain(&e);
        assert!(s.contains("error sending request"), "keeps the operation");
        assert!(s.contains("unexpected eof while reading"), "and names the fault: {s}");
    }

    /// A chain that restates its parent should not print it twice — the point
    /// is a line somebody reads, not every link for its own sake.
    #[test]
    fn a_repeated_cause_is_not_restated() {
        let e = Layer("connect error", Some(Box::new(Layer("connect error", None))));
        assert_eq!(error_chain(&e), "connect error");
    }

    /// `or_warn` keeps the caller's own absence (`Ok(None)` stays `Some(None)`)
    /// apart from a failure, which is the whole point of not using `.ok()`.
    #[test]
    fn or_warn_keeps_an_absence_apart_from_a_failure() {
        let found: Result<Option<i64>, Layer> = Ok(Some(3));
        let absent: Result<Option<i64>, Layer> = Ok(None);
        let failed: Result<Option<i64>, Layer> = Err(Layer("pool timed out", None));
        assert_eq!(found.or_warn("t"), Some(Some(3)));
        assert_eq!(absent.or_warn("t"), Some(None));
        assert_eq!(failed.or_warn("t"), None);
    }
}
