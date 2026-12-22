//! UPnP events (GENA): the renderer calls Tapedeck when something changes.
//!
//! What it sends is not read. The callback is an open door on the network, so
//! all it can do is make Tapedeck ask the renderer sooner, and only for a
//! token nobody was told but that renderer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use reqwest::{Method, Url};
use tokio::sync::Notify;

use super::description::Renderer;

/// Asked for. The renderer decides, and says so.
const LEASE_SECS: u64 = 300;
/// After a refusal, how long before asking again.
const RETRY: Duration = Duration::from_secs(300);
/// Under `/api/`, so a proxy that passes the API passes this too.
pub const PATH: &str = "/api/v1/sources/upnp/events";

fn bells() -> MutexGuard<'static, HashMap<String, Arc<Notify>>> {
    static BELLS: OnceLock<Mutex<HashMap<String, Arc<Notify>>>> = OnceLock::new();
    BELLS.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner())
}

/// A renderer called. False for a token that isn't one of ours.
pub fn ring(token: &str) -> bool {
    match bells().get(token) {
        Some(b) => {
            b.notify_one();
            true
        }
        None => false,
    }
}

/// One renderer's subscription, for as long as it is being watched.
pub struct Subscription {
    http: reqwest::Client,
    token: String,
    callback: Option<String>,
    events: Option<Url>,
    bell: Arc<Notify>,
    sid: Option<String>,
    /// When to renew, or to try again.
    next: Instant,
}

impl Subscription {
    pub fn new(http: &reqwest::Client, r: &Renderer, callback: Option<&str>) -> Self {
        let token = format!("{:032x}", rand::random::<u128>());
        let bell = Arc::new(Notify::new());
        let callback = callback
            .filter(|_| r.events.is_some())
            .map(|c| format!("{}{PATH}/{token}", c.trim_end_matches('/')));
        if callback.is_some() {
            bells().insert(token.clone(), bell.clone());
        }
        Subscription {
            http: http.clone(),
            token,
            callback,
            events: r.events.clone(),
            bell,
            sid: None,
            next: Instant::now(),
        }
    }

    pub fn live(&self) -> bool {
        self.sid.is_some()
    }

    pub async fn rung(&self) {
        self.bell.notified().await;
    }

    /// Subscribe, or renew when it is time. Failing costs nothing but speed.
    pub async fn keep(&mut self, http: &reqwest::Client, r: &Renderer) {
        let (Some(callback), Some(url)) = (&self.callback, &r.events) else { return };
        if Instant::now() < self.next {
            return;
        }
        let method = Method::from_bytes(b"SUBSCRIBE").expect("a valid method");
        let req =
            http.request(method, url.clone()).header("TIMEOUT", format!("Second-{LEASE_SECS}"));
        let req = match &self.sid {
            Some(sid) => req.header("SID", sid),
            None => req.header("CALLBACK", format!("<{callback}>")).header("NT", "upnp:event"),
        };
        let renewing = self.sid.is_some();
        let got = req.send().await.ok().filter(|r| r.status().is_success());
        let header = |n: &str| {
            got.as_ref().and_then(|r| r.headers().get(n)?.to_str().ok()).map(str::to_string)
        };
        // A renewal need not repeat the SID.
        let sid = header("sid").or_else(|| self.sid.clone().filter(|_| got.is_some()));
        let lease = header("timeout")
            .and_then(|t| t.to_lowercase().strip_prefix("second-")?.parse::<u64>().ok())
            .unwrap_or(LEASE_SECS)
            .clamp(30, 1800);
        self.sid = sid;
        self.next = Instant::now()
            + match (&self.sid, renewing) {
                (Some(_), _) => Duration::from_secs(lease / 2),
                // It forgot us, as after a restart: start over at once.
                (None, true) => Duration::ZERO,
                (None, false) => RETRY,
            };
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        bells().remove(&self.token);
        // Tell the renderer to stop calling. Nobody waits for the answer.
        let (Some(sid), Some(url)) = (self.sid.take(), self.events.take()) else { return };
        let (Ok(rt), Ok(method)) =
            (tokio::runtime::Handle::try_current(), Method::from_bytes(b"UNSUBSCRIBE"))
        else {
            return;
        };
        let req = self.http.request(method, url).header("SID", sid);
        rt.spawn(async move { req.send().await });
    }
}
