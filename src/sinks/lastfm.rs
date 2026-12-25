use super::ScrobbleSink;
use crate::models::Play;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::sleep;
use tracing::{debug, error, info, warn};

/// Tapedeck's registered Last.fm application credentials.
///
/// These are baked in on purpose. Last.fm issues one key per *application*, not
/// per user — every desktop scrobbler (fooyin, Audacious, Clementine…) ships its
/// key the same way, because a client-side app has nowhere to hide one. They
/// identify Tapedeck; the thing that authorises a scrobble is the per-user
/// session key obtained through the auth flow and stored in `user_connections`.
/// So this is not a secret worth protecting — it just means users don't have to
/// register their own app before connecting Last.fm.
///
/// They are only the default: an operator can set `LASTFM_API_KEY` and
/// `LASTFM_API_SECRET` (or `[lastfm]` in tapedeck.toml) to an application of
/// their own, which is how an instance keeps reading from Last.fm when the
/// built-in key is refused (since 2026-12 every read with it answers 403,
/// error 33 "Pro Required"; #85). Read them through [`api_key`] and
/// [`api_secret`], never these.
pub const BUILTIN_API_KEY: &str = "f90c2a1009b9e296ad339bd65e059ec7";
pub const BUILTIN_SECRET: &str = "7f5ef26759ce73de771845e65375050e";

// The pair in force. Replaced when an admin saves a new one in Settings
// (#142), so it can't be a OnceLock any more; each replacement leaks its two
// strings so callers can keep taking `&'static str`. An admin changing the key
// a handful of times in a process's life costs a few hundred bytes.
static APP: std::sync::RwLock<Option<(&'static str, &'static str)>> = std::sync::RwLock::new(None);

/// Use this application key and secret for every Last.fm call from now on.
pub fn set_app_credentials(api_key: String, secret: String) {
    let pair: (&'static str, &'static str) =
        (Box::leak(api_key.into_boxed_str()), Box::leak(secret.into_boxed_str()));
    *APP.write().unwrap_or_else(|p| p.into_inner()) = Some(pair);
}

fn app() -> (&'static str, &'static str) {
    APP.read().unwrap_or_else(|p| p.into_inner()).unwrap_or((BUILTIN_API_KEY, BUILTIN_SECRET))
}

/// The Last.fm application key this instance uses: the operator's, else the
/// built-in one.
pub fn api_key() -> &'static str {
    app().0
}

/// The secret that goes with [`api_key`].
pub fn api_secret() -> &'static str {
    app().1
}

/// What a person is told when Last.fm refuses a read with error 33.
pub const PRO_REQUIRED: &str = "Last.fm refused: reading from Last.fm with this instance's \
     API key needs an active Last.fm Pro subscription on the key's account (error 33). \
     An admin can set this instance's own Last.fm application in Settings → Operations.";

/// Last.fm's refusal in a response body (`{"error": n, "message": "…"}`), said
/// for a person; `None` when the body is not one. Read before the HTTP status:
/// a refusal comes as a 4xx *with* this body, and "Last.fm returned 403" says
/// nothing about why (#85).
pub fn refusal(body: &serde_json::Value) -> Option<String> {
    let code = body.get("error")?.as_i64()?;
    let message = body.get("message").and_then(|m| m.as_str()).unwrap_or("no reason given");
    Some(match code {
        33 => PRO_REQUIRED.to_string(),
        _ => format!("Last.fm refused: {message} (error {code})"),
    })
}

/// The first ignored scrobble in a `track.scrobble` answer, if any.
///
/// `scrobbles.scrobble` is an object for one scrobble and an array for
/// several; each carries `ignoredMessage: {code, "#text"}`, code "0" when it
/// was accepted. Codes 1–4 (artist ignored, track ignored, timestamp too old,
/// too new) are for good; 5 (daily limit) and anything unknown may pass later.
pub(crate) fn ignored_in(body: &serde_json::Value) -> Option<super::Ignored> {
    let s = &body["scrobbles"]["scrobble"];
    let all: Vec<&serde_json::Value> = match s {
        serde_json::Value::Array(a) => a.iter().collect(),
        serde_json::Value::Object(_) => vec![s],
        _ => Vec::new(),
    };
    all.into_iter().find_map(|one| {
        let m = &one["ignoredMessage"];
        let code = match &m["code"] {
            serde_json::Value::String(c) => c.trim().parse::<i64>().ok()?,
            serde_json::Value::Number(n) => n.as_i64()?,
            _ => return None,
        };
        if code == 0 {
            return None;
        }
        let what = match code {
            1 => "artist ignored",
            2 => "track ignored",
            3 => "timestamp too old",
            4 => "timestamp too new",
            5 => "daily scrobble limit reached",
            _ => "ignored",
        };
        let text = m["#text"].as_str().map(str::trim).filter(|t| !t.is_empty());
        let reason = match text {
            Some(t) if !t.eq_ignore_ascii_case(what) => {
                format!("Last.fm ignored it: {what} ({t}; code {code})")
            }
            _ => format!("Last.fm ignored it: {what} (code {code})"),
        };
        Some(super::Ignored { reason, permanent: (1..=4).contains(&code) })
    })
}

/// A scrobble sink for Last.fm-compatible APIs (Last.fm, Libre.fm, or any GNU FM instance).
pub struct LastFmSink {
    api_key: String,
    secret: String,
    session_key: String,
    client: Client,
    base_url: String,
    service_name: String,
}

impl LastFmSink {
    /// Create a sink for Last.fm (api.audioscrobbler.com).
    pub fn new(api_key: String, secret: String, session_key: String) -> Self {
        Self::with_url(
            api_key,
            secret,
            session_key,
            "https://ws.audioscrobbler.com/2.0/".to_string(),
            "Last.fm".to_string(),
        )
    }

    /// Create a sink for Libre.fm (libre.fm) or any GNU FM-compatible server.
    pub fn libre_fm(
        api_key: String,
        secret: String,
        session_key: String,
        base_url: Option<String>,
    ) -> Self {
        Self::with_url(
            api_key,
            secret,
            session_key,
            base_url.unwrap_or_else(|| "https://libre.fm/2.0/".to_string()),
            "Libre.fm".to_string(),
        )
    }

    /// Create a sink with a custom API URL and service name.
    pub fn with_url(
        api_key: String,
        secret: String,
        session_key: String,
        base_url: String,
        service_name: String,
    ) -> Self {
        let app_name = env!("CARGO_PKG_NAME");
        let app_version = env!("CARGO_PKG_VERSION");
        let user_agent = format!("{}/{}", app_name, app_version);

        let client =
            // A timeout, for the reason ListenBrainz's client grew one: this
            // call is awaited inline on the engine tick, and without one a hung
            // connection is bounded only by the OS.
            crate::outbound::builder()
                .timeout(std::time::Duration::from_secs(30))
                .user_agent(user_agent)
                .build()
                // Fails only where Client::new() would panic too (no TLS backend);
                // falling back to it would quietly drop the timeout.
                .expect("reqwest client");

        Self {
            api_key,
            secret,
            session_key,
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            service_name,
        }
    }

    fn api_endpoint(&self) -> &str {
        &self.base_url
    }

    fn generate_signature(&self, params: &[(String, String)]) -> String {
        let mut sorted_params: Vec<_> = params.iter().collect();
        sorted_params.sort_by(|a, b| a.0.cmp(&b.0));

        let mut sig_base = String::new();
        for (k, v) in sorted_params {
            sig_base.push_str(k);
            sig_base.push_str(v);
        }
        sig_base.push_str(&self.secret);

        let digest = md5::compute(sig_base.as_bytes());
        format!("{:x}", digest)
    }
}

#[async_trait]
impl ScrobbleSink for LastFmSink {
    fn name(&self) -> &str {
        &self.service_name
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn scrobble(&self, plays: &[Play]) -> Result<(), Box<dyn std::error::Error>> {
        if plays.is_empty() {
            return Ok(());
        }

        info!("Submitting {} plays to {}...", plays.len(), self.service_name);

        for chunk in plays.chunks(50) {
            let mut params: Vec<(String, String)> = Vec::new();
            params.push(("method".into(), "track.scrobble".into()));
            params.push(("api_key".into(), self.api_key.clone()));
            params.push(("sk".into(), self.session_key.clone()));

            for (i, play) in chunk.iter().enumerate() {
                debug!(
                    "Preparing {} scrobble for: {} - {}",
                    self.service_name, play.artist, play.title
                );

                params.push((format!("artist[{}]", i), play.artist.clone()));
                params.push((format!("track[{}]", i), play.title.clone()));
                params.push((format!("timestamp[{}]", i), play.timestamp.to_string()));

                if let Some(ref album) = play.album {
                    params.push((format!("album[{}]", i), album.clone()));
                }

                if let Some(ref artists) = play.artists {
                    if let Some(album_artist) = artists.first() {
                        if album_artist != &play.artist {
                            params.push((format!("albumArtist[{}]", i), album_artist.clone()));
                        }
                    }
                }

                if let Some(duration) = play.duration {
                    params.push((format!("duration[{}]", i), duration.to_string()));
                }

                if let Some(track_num) = play.track_number {
                    params.push((format!("trackNumber[{}]", i), track_num.to_string()));
                }

                if let Some(ref mbid) = play.mbid_recording {
                    params.push((format!("mbid[{}]", i), mbid.clone()));
                    debug!("Including recording MBID for '{}': {}", play.title, mbid);
                }
            }

            let signature = self.generate_signature(&params);
            params.push(("api_sig".into(), signature));
            params.push(("format".into(), "json".into()));

            let form_data: HashMap<String, String> = params.into_iter().collect();

            // Retry transient failures with exponential backoff so a flaky
            // network or a brief service outage doesn't fail the scrobble.
            const MAX_RETRIES: u32 = 3;
            let mut backoff = 2u64;
            let mut attempt = 0u32;
            loop {
                attempt += 1;
                match self.client.post(self.api_endpoint()).form(&form_data).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        // A 200 is not an acceptance: Last.fm answers 200 for a
                        // scrobble it ignores and says so in the body (#85).
                        let body: serde_json::Value = resp.json().await.unwrap_or_default();
                        if let Some(ignored) = ignored_in(&body) {
                            warn!(
                                "{} ignored a scrobble of {} plays: {}",
                                self.service_name,
                                chunk.len(),
                                ignored.reason
                            );
                            return Err(Box::new(ignored));
                        }
                        debug!(
                            "Successfully submitted chunk of {} plays to {}",
                            chunk.len(),
                            self.service_name
                        );
                        break;
                    }
                    Ok(resp) => {
                        let status = resp.status();
                        let error_text = resp.text().await.unwrap_or_default();
                        if attempt >= MAX_RETRIES {
                            error!(
                                "{} submission failed after {} attempts (status {}): {}",
                                self.service_name, attempt, status, error_text
                            );
                            return Err(
                                format!("{} API Error: {}", self.service_name, error_text).into()
                            );
                        }
                        warn!(
                            "{} submission failed (status {}), retry {}/{} in {}s",
                            self.service_name, status, attempt, MAX_RETRIES, backoff
                        );
                        sleep(Duration::from_secs(backoff)).await;
                        backoff *= 2;
                    }
                    Err(e) => {
                        if attempt >= MAX_RETRIES {
                            error!(
                                "{} request failed after {} attempts: {}",
                                self.service_name, attempt, e
                            );
                            return Err(Box::new(e));
                        }
                        warn!(
                            "{} request error, retry {}/{} in {}s: {}",
                            self.service_name, attempt, MAX_RETRIES, backoff, e
                        );
                        sleep(Duration::from_secs(backoff)).await;
                        backoff *= 2;
                    }
                }
            }
        }

        info!("✅ Successfully submitted {} plays to {}", plays.len(), self.service_name);
        Ok(())
    }

    /// `track.love` / `track.unlove`. Last.fm matches on the artist and track
    /// names, not the MBID, so `mbid` is unused here — it's carried for
    /// ListenBrainz, which needs it.
    async fn set_loved(
        &self,
        artist: &str,
        title: &str,
        _mbid: Option<&str>,
        loved: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let method = if loved { "track.love" } else { "track.unlove" };
        let mut params: Vec<(String, String)> = vec![
            ("method".into(), method.into()),
            ("api_key".into(), self.api_key.clone()),
            ("sk".into(), self.session_key.clone()),
            ("artist".into(), artist.to_string()),
            ("track".into(), title.to_string()),
        ];
        let signature = self.generate_signature(&params);
        params.push(("api_sig".into(), signature));
        params.push(("format".into(), "json".into()));

        let form_data: HashMap<String, String> = params.into_iter().collect();
        let resp = self.client.post(self.api_endpoint()).form(&form_data).send().await?;
        if resp.status().is_success() {
            info!(
                "{} {} — {} on {}",
                if loved { "❤️ Loved" } else { "Un-loved" },
                artist,
                title,
                self.service_name
            );
            Ok(())
        } else {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            Err(format!("{} {} failed (status {}): {}", self.service_name, method, status, body)
                .into())
        }
    }

    /// `track.updateNowPlaying` — the same signed form POST as a scrobble, but
    /// unindexed and with no timestamp, since it describes a single track that
    /// is playing rather than one that finished.
    ///
    /// Deliberately **not** retried. Now-playing is ephemeral: the next tick
    /// supersedes it, so a backoff loop would only queue stale state behind a
    /// flaky network and report it as current. A failure is logged and dropped.
    async fn update_now_playing(&self, play: &Play) -> Result<(), Box<dyn std::error::Error>> {
        let mut params: Vec<(String, String)> = vec![
            ("method".into(), "track.updateNowPlaying".into()),
            ("api_key".into(), self.api_key.clone()),
            ("sk".into(), self.session_key.clone()),
            ("artist".into(), play.artist.clone()),
            ("track".into(), play.title.clone()),
        ];

        if let Some(ref album) = play.album {
            params.push(("album".into(), album.clone()));
        }
        if let Some(ref artists) = play.artists {
            if let Some(album_artist) = artists.first() {
                if album_artist != &play.artist {
                    params.push(("albumArtist".into(), album_artist.clone()));
                }
            }
        }
        if let Some(duration) = play.duration {
            params.push(("duration".into(), duration.to_string()));
        }
        if let Some(track_num) = play.track_number {
            params.push(("trackNumber".into(), track_num.to_string()));
        }
        if let Some(ref mbid) = play.mbid_recording {
            params.push(("mbid".into(), mbid.clone()));
        }

        let signature = self.generate_signature(&params);
        params.push(("api_sig".into(), signature));
        params.push(("format".into(), "json".into()));

        let form_data: HashMap<String, String> = params.into_iter().collect();

        let resp = self.client.post(self.api_endpoint()).form(&form_data).send().await?;
        if resp.status().is_success() {
            debug!("Now playing sent to {}: {} - {}", self.service_name, play.artist, play.title);
            Ok(())
        } else {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            Err(format!("{} now-playing failed (status {}): {}", self.service_name, status, body)
                .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ignored_in;

    // The shape of Last.fm's `track.scrobble` answer (format=json) as its API
    // documentation gives it: one scrobble is an object, `ignoredMessage.code`
    // a string. Not a capture from a live account (#85 found the gap by
    // reading the code), so the parse also accepts a number and an array.
    const IGNORED_OLD: &str = r##"{"scrobbles":{"scrobble":{"artist":{"corrected":"0","#text":"Test"},
        "album":{"corrected":"0"},"track":{"corrected":"0","#text":"Test"},
        "ignoredMessage":{"code":"3","#text":"Timestamp failed filter"},
        "albumArtist":{"corrected":"0","#text":""},"timestamp":"1000000"},
        "@attr":{"ignored":1,"accepted":0}}}"##;
    const ACCEPTED: &str = r##"{"scrobbles":{"scrobble":{"artist":{"corrected":"0","#text":"Test"},
        "ignoredMessage":{"code":"0","#text":""},"timestamp":"1765000000"},
        "@attr":{"ignored":0,"accepted":1}}}"##;

    #[test]
    fn an_ignored_scrobble_is_read_with_its_reason() {
        let v: serde_json::Value = serde_json::from_str(IGNORED_OLD).unwrap();
        let i = ignored_in(&v).expect("ignored");
        assert!(i.permanent, "too old is for good");
        assert!(i.reason.contains("timestamp too old"), "{}", i.reason);
        assert!(i.reason.contains("Timestamp failed filter"), "{}", i.reason);
    }

    #[test]
    fn an_accepted_scrobble_is_not_ignored() {
        let v: serde_json::Value = serde_json::from_str(ACCEPTED).unwrap();
        assert!(ignored_in(&v).is_none());
    }

    #[test]
    fn the_daily_limit_is_asked_again_and_arrays_are_read() {
        let v = serde_json::json!({"scrobbles": {"scrobble": [
            {"ignoredMessage": {"code": "0", "#text": ""}},
            {"ignoredMessage": {"code": 5, "#text": "Daily scrobble limit exceeded"}}
        ]}});
        let i = ignored_in(&v).expect("ignored");
        assert!(!i.permanent);
        assert!(i.reason.contains("daily scrobble limit"), "{}", i.reason);
    }
}
