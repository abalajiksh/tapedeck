//! Custom scoring (#181, design/0009): a member's own Luau script, scoring
//! their own listens, sittings, albums and artists.
//!
//! Three parts: [`world`] is everything of theirs a script may read, loaded in
//! one go before it starts; [`engine`] runs the script over it, sandboxed and
//! under limits; [`worker`] keeps the stored scores in step. A script never
//! touches the database, so what it can see is decided in one place, in Rust,
//! by `user_id`.

pub mod engine;
pub mod preview;
pub mod worker;
pub mod world;

use std::sync::atomic::{AtomicU8, Ordering};

/// Who may use a script on this instance (`scoring.scripts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Nobody: every script is out of use.
    Off,
    /// Whom an admin has allowed.
    Chosen,
    Everyone,
}

impl Policy {
    pub fn parse(s: &str) -> Option<Policy> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "off" => Policy::Off,
            "chosen" => Policy::Chosen,
            "everyone" => Policy::Everyone,
            _ => return None,
        })
    }

    pub fn allows(self, chosen: bool) -> bool {
        match self {
            Policy::Off => false,
            Policy::Chosen => chosen,
            Policy::Everyone => true,
        }
    }
}

static POLICY: AtomicU8 = AtomicU8::new(1);

/// Set once, at start, from the configuration.
pub fn set_policy(p: Policy) {
    POLICY.store(p as u8, Ordering::Relaxed);
}

pub fn policy() -> Policy {
    match POLICY.load(Ordering::Relaxed) {
        0 => Policy::Off,
        2 => Policy::Everyone,
        _ => Policy::Chosen,
    }
}

/// One script at a time on the whole instance: each may take an eighth of the
/// machine's memory.
pub static TURN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
