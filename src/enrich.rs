//! Backfills that fill in metadata the ingest path doesn't have: lyrics
//! language, and release year for the by-decade breakdown. Both are bounded per
//! call so the MusicBrainz rate limit is respected, and both are driven by the
//! engine's periodic tick.
//!
//! Language backfill: classify listens that don't have a language yet.
//!
//! Script detection is free and applied to everything; the MusicBrainz
//! work-language lookup is bounded per call (`mb_budget`) so we respect the API
//! rate limit. Shared by the engine's periodic tick and the manual "enrich now"
//! endpoint.

use crate::db::ArtworkLookup;
use crate::db::Database;
use crate::language::{script_language, DEFAULT_LANGUAGE};
use crate::logging::OrWarn;
use crate::metadata::ArtworkProvider;
use crate::models::Play;
use crate::musicbrainz::MusicBrainzClient;
use tracing::debug;

/// Classify up to `batch` un-languaged listens, using at most `mb_budget`
/// MusicBrainz lookups. Returns how many were classified this call. Rows that
/// need MusicBrainz but exceed the budget are left for the next call.
pub async fn backfill_languages(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    let rows = match db.scrobbles_needing_language(batch).await {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    let mut budget = mb_budget;

    for (id, title, album, mbid) in rows {
        // Tier 1: script detection (instant, non-Latin).
        if let Some(lang) = script_language(&title, album.as_deref()) {
            if db.set_scrobble_language(id, lang, "script").await.is_ok() {
                done += 1;
            }
            continue;
        }
        // Tier 2: MusicBrainz work-language (bounded), else default.
        match mbid.filter(|m| !m.is_empty()) {
            Some(m) if budget > 0 => {
                budget -= 1;
                let lang = mb
                    .fetch_recording_language(&m)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| DEFAULT_LANGUAGE.to_string());
                if db.set_scrobble_language(id, &lang, "work").await.is_ok() {
                    done += 1;
                }
            }
            Some(_) => { /* has an MBID but budget spent — leave for the next pass */ }
            None => {
                if db.set_scrobble_language(id, DEFAULT_LANGUAGE, "default").await.is_ok() {
                    done += 1;
                }
            }
        }
    }
    done
}

/// What one lyrics pass did. The engine logs it, and the tests read it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LyricsPass {
    /// Candidates read from the queue.
    pub considered: usize,
    /// Candidates the cache already had an answer for, so no request was made.
    pub answered: usize,
    /// LRCLIB requests made.
    pub asked: usize,
    /// Tracks whose language this pass wrote.
    pub languages: usize,
    /// Requests that never reached LRCLIB.
    pub unreachable: usize,
    /// LRCLIB asked us to wait, and the pass stopped there.
    pub rate_limited: bool,
    /// Tracks LRCLIB has not been asked about yet, before this pass.
    pub waiting: i64,
    /// Tracks asked and answered without a language (Latin-script words, or
    /// a miss still believed): done, not waiting.
    pub settled: i64,
}

/// Ask LRCLIB about tracks whose language is still unresolved, and take the
/// answer from the script of the lyric.
///
/// **The tier between MusicBrainz's work language and the shrug.** `script_language`
/// settles any title written in a non-Latin script and gives up on Latin text,
/// so a *transliterated* title falls all the way through to `DEFAULT_LANGUAGE`
/// — 45% of a real listening window, drawn on the page next to real categories.
/// The lyric is where that title's own script went.
///
/// Three things this returns that nothing else could:
///
/// * **A language for a romanised title.** Measured against the live API:
///   "Heize — Star", romanised in both fields, comes back 504 Hangul characters
///   to 69 Latin.
/// * **`Instrumental` as a real answer.** A track with no words has no
///   language, which the vocabulary could not previously say — every listen was
///   either classified or shrugged at.
/// * **Nothing at all, honestly.** A Latin lyric leaves the row exactly as it
///   was rather than asserting English, because telling French from English is
///   a different problem needing a different tool.
///
/// Budgeted per track rather than per listen: a lyric is a property of the
/// song, so a track played fifty times is one request. A 429 **stops the pass**
/// — the docs say a client that ignores `Retry-After` may be banned, and that
/// would cost every Tapedeck instance the feature rather than only this one.
///
/// **Two tiers, and the user's own library goes first.** They tag their own
/// albums, so their words are the right pressing with their own corrections in
/// them — the vision rule that the user's own library beats any provider, in
/// the one place where the provider is a free service being asked nicely.
/// A library hit costs no LRCLIB request and no politeness budget, so a
/// well-tagged library makes this pass nearly free.
///
/// **The one exception is timing** (Ashwin's call, 2026-08-31): a tagged lyric
/// is often plain text where LRCLIB has a timed one, and only a timed lyric can
/// follow the deck in the reader. So a library lyric that is *already timed*
/// settles it outright; a plain one still asks LRCLIB, and loses only if LRCLIB
/// has cues. A person's own correction beats both, which `remember_library`
/// and `remember` both enforce by refusing a row holding `edited`.
///
/// ## Only what has not been asked yet, newest first (#150)
///
/// The queue is ordered by each track's **latest** listen, newest first, so a
/// track somebody has just played is looked up within a pass or two instead
/// of waiting behind the whole history.
///
/// **Answered tracks are left out before the window is cut.** A lyric in
/// Latin script, and a miss, decide no language, so those tracks never leave
/// the language queue. Until v0.140.0 they filled the window: a pass read 320
/// tracks it had already asked about to find the one it hadn't, and a
/// resumable backlog walked the whole history to get past them. Now the
/// whole queue is read (keys only, one scan), the lyrics cache's answered
/// keys (one scan of the other database, folded in Rust, so never a SQL join)
/// are taken away, and the window is cut from what is left. A miss whose 30
/// days are up is unanswered again and comes back by itself. An answer that
/// carries a language stays in: re-reading it is free and writes the
/// language onto listens that arrived after it was asked.
///
/// An error reading the queue is returned rather than read as "nothing to
/// do": that reading is what hid the Postgres failure in #147 for a release.
/// An unreadable *cache* only loses the filter: every candidate is still
/// checked against it one by one, as before.
pub async fn backfill_lyrics(
    db: &Database,
    lyrics: &crate::lyrics::LyricsClient,
    budget: i64,
) -> Result<LyricsPass, sqlx::Error> {
    // More candidates than budget: a library hit costs no request, and an
    // answer carrying a language is re-read for nothing.
    let window = (budget.max(1) * 20) as usize;
    let mut pass = LyricsPass::default();
    let mut servers = LibraryClients::default();
    let mut spent = 0i64;

    let queue = db.language_queue().await?;
    let answered = lyrics.answered().await.unwrap_or_default();
    let (waiting, settled) = crate::lyrics::LyricsClient::split_queue(queue, &answered);
    pass.waiting = waiting.len() as i64;
    pass.settled = settled;
    let rows: Vec<_> = waiting.into_iter().take(window).collect();
    let candidates = db.language_candidates(rows).await?;
    lyrics_window(db, lyrics, &mut servers, candidates, budget, &mut spent, &mut pass).await;
    Ok(pass)
}

/// One window of the lyrics queue: answered tracks cost nothing, the rest go
/// through [`resolve_lyrics`] while the budget lasts.
async fn lyrics_window(
    db: &Database,
    lyrics: &crate::lyrics::LyricsClient,
    servers: &mut LibraryClients,
    candidates: Vec<crate::db::LanguageCandidate>,
    budget: i64,
    spent: &mut i64,
    pass: &mut LyricsPass,
) {
    pass.considered += candidates.len();

    // Where each of them sits in the user's own servers: one bounded scan for
    // the whole batch rather than a lookup per track.
    let keys: Vec<String> = candidates.iter().map(|c| c.key.clone()).collect();
    let refs = db
        .library_refs_for_tracks(&keys)
        .await
        .or_warn("backfill_lyrics: library_refs_for_tracks")
        .unwrap_or_default();

    for cand in candidates {
        let crate::db::LanguageCandidate { key, title, artist, album, duration, .. } = cand;

        // Already answered — for or against — costs nothing to re-read.
        if let Some(f) = lyrics.cached(&artist, &title).await {
            pass.answered += 1;
            if let Some(lang) = language_from(&f) {
                match db.set_track_language(&artist, &title, &lang, "lyrics").await {
                    Ok(_) => pass.languages += 1,
                    Err(e) => {
                        tracing::warn!("🎤 could not write the language of {artist} — {title}: {e}")
                    }
                }
            }
            continue;
        }

        // Both tiers, in `resolve_lyrics` — the one copy of the ordering rule.
        // `spent >= budget` withholds only the *LRCLIB* half: their own library
        // costs nothing and is asked either way.
        let out = resolve_lyrics(
            db,
            lyrics,
            servers,
            refs.get(&key),
            &artist,
            &title,
            album.as_deref(),
            duration,
            *spent < budget,
        )
        .await;
        if out.asked {
            *spent += 1;
            pass.asked += 1;
        }
        if out.language_set {
            pass.languages += 1;
        }
        match out.resolved {
            Resolved::RateLimited(secs) => {
                // Stop, rather than sleep through it holding the budget open.
                // The next pass is minutes away.
                tracing::warn!(
                    "🎤 LRCLIB asked us to wait {secs}s — pausing lyrics until the next pass"
                );
                pass.rate_limited = true;
                return;
            }
            Resolved::Unreachable => {
                pass.unreachable += 1;
                if *spent >= budget {
                    return;
                }
            }
            // Nothing from the library and no budget left to ask LRCLIB: every
            // candidate after this one is in the same position, so stop.
            Resolved::Nothing if *spent >= budget => return,
            _ => {}
        }
    }
}

/// What one track's lyric lookup concluded.
///
/// **The last two are the distinction this whole enum exists for.** *Asked, and
/// there is nothing* is a fact about the track; *could not ask* is a fact about
/// the request, and reporting the second as the first tells somebody their song
/// has no words when nobody ever managed to look. The same line
/// `/physical/:id/durations` draws, and the reason `unavailable` is a field
/// rather than a 5xx.
pub enum Resolved {
    /// Settled — this is what is now stored.
    Words(crate::lyrics::Found),
    /// LRCLIB asked us to wait. The backfill stops the pass rather than
    /// sleeping through it; a handler reports it and asks the caller to retry.
    RateLimited(u64),
    /// LRCLIB could not be reached at all. Nothing was learned and nothing was
    /// cached — in particular no miss, which would retire the track for a month
    /// on the strength of a network blip.
    Unreachable,
    /// Asked, and nothing came back.
    Nothing,
}

/// The result of one lookup, and what it cost.
pub struct LyricOutcome {
    pub resolved: Resolved,
    /// Whether an **LRCLIB** request was actually made — the thing a budget
    /// paces. A library hit costs nothing and is not counted here.
    pub asked: bool,
    /// Whether a language was concluded and written to the listens.
    pub language_set: bool,
}

/// Look one track up across both tiers, and store whatever comes back.
///
/// **This is the only copy of the ordering rule**, which is why it is a function
/// rather than a shape repeated per caller: the backfill, the reader's page
/// load and the *Look for the words* button all resolve a track the same way,
/// and three copies of "a plain library lyric still asks LRCLIB, and loses only
/// to cues" would drift. It has already been subtle enough to be worth a
/// paragraph of its own — see [`backfill_lyrics`].
///
/// `ask_lrclib` withholds the second tier only. Their own library has no rate
/// limit and no shared budget, so it is asked whatever the answer.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_lyrics(
    db: &Database,
    lyrics: &crate::lyrics::LyricsClient,
    servers: &mut LibraryClients,
    lib_ref: Option<&crate::db::LibraryRef>,
    artist: &str,
    title: &str,
    album: Option<&str>,
    duration: Option<i64>,
    ask_lrclib: bool,
) -> LyricOutcome {
    use crate::lyrics::Found;

    // Settling: a lookup that concluded a language writes it to the listens.
    // Done here rather than at each call site because every caller did it
    // identically, and one that forgot would leave a track with words and no
    // language — which looks exactly like a lyric that was never fetched.
    let settle = |found: Found, asked: bool| async move {
        let language_set = match language_from(&found) {
            Some(lang) => db.set_track_language(artist, title, &lang, "lyrics").await.is_ok(),
            None => false,
        };
        LyricOutcome { resolved: Resolved::Words(found), asked, language_set }
    };

    // Tier one: their own library. No budget, no rate limit.
    let mut from_library: Option<Found> = None;
    let mut label = "Library";
    if let Some(r) = lib_ref {
        let fetched = servers.fetch(db, r).await;
        if fetched.is_none() {
            // Theirs had none, or did not answer: the reader falls back to the
            // shared words, or another listener's, for a day (#137).
            if let Err(e) = lyrics.remember_library_miss(r.user_id, artist, title).await {
                tracing::debug!("🎤 could not record a library miss: {e}");
            }
        }
        if let Some((plain, synced)) = fetched {
            let timed = synced.is_some();
            label = library_label(&r.source_name);
            match lyrics.remember_library(r.user_id, artist, title, plain, synced, label).await {
                Ok(f) => {
                    // A timed lyric of their own settles it: nothing LRCLIB
                    // could return would be preferred, so it is not asked.
                    if timed {
                        return settle(f, false).await;
                    }
                    from_library = Some(f);
                }
                Err(e) => tracing::debug!("🎤 could not store library lyrics: {e}"),
            }
        }
    }

    if !ask_lrclib {
        // Their plain words are already stored; stopping here loses nothing but
        // the chance of finding cues, which a later pass can still do.
        return match from_library {
            Some(f) => settle(f, false).await,
            None => LyricOutcome { resolved: Resolved::Nothing, asked: false, language_set: false },
        };
    }

    // Tier two: LRCLIB, which is the rate-limited one and therefore the one the
    // budget is for.
    let found = match lyrics.fetch(artist, title, album, duration).await {
        Ok(f) => f,
        Err(crate::lyrics::LyricsError::RateLimited(secs)) => {
            return LyricOutcome {
                resolved: Resolved::RateLimited(secs),
                asked: true,
                language_set: false,
            };
        }
        Err(e) => {
            tracing::debug!("🎤 lyrics lookup failed for {artist} — {title}: {e}");
            // Their plain words still stand; `fetch` wrote nothing.
            return match from_library {
                Some(f) => settle(f, true).await,
                None => LyricOutcome {
                    resolved: Resolved::Unreachable,
                    asked: true,
                    language_set: false,
                },
            };
        }
    };

    // **The whole of the ordering rule, in one condition.** LRCLIB only
    // displaces their own words when it brings cues they did not have.
    let resolved = match (&from_library, &found) {
        (Some(_), Found::Lyrics { synced: Some(_), .. }) => found,
        (Some(lib), _) => {
            // Nothing better came back. Restore their words, which `fetch` has
            // just written over with a worse answer.
            let (plain, synced) = match lib {
                Found::Lyrics { plain, synced, .. } => (plain.clone(), synced.clone()),
                _ => (None, None),
            };
            if let Some(r) = lib_ref {
                let _ =
                    lyrics.remember_library(r.user_id, artist, title, plain, synced, label).await;
            }
            lib.clone()
        }
        (None, _) => found,
    };
    settle(resolved, true).await
}

/// Fetch one track's lyrics from the user's own library, if it is in one.
///
/// The on-demand half of tier one: the backfill fills the cache in the
/// background, and this covers a track somebody opens the reader on before the
/// trickle has reached it. Their own server has none of the constraints that
/// make LRCLIB a trickle — no rate limit, no politeness budget, no shared
/// service to be considerate of — so asking it on a page load is fair where
/// asking LRCLIB would not be. **That is the whole reason `ask_lrclib` is
/// false here**, and the line between this and [`lyrics_now`], which a person
/// asks for by pressing a button.
///
/// Returns whether anything was stored, so the caller can re-read the cache.
pub async fn lyrics_from_library_now(
    db: &Database,
    lyrics: &crate::lyrics::LyricsClient,
    user_id: i64,
    artist: &str,
    title: &str,
) -> bool {
    let Ok(Some(r)) = db.library_ref_for_track(user_id, title, artist).await else {
        return false;
    };
    let mut servers = LibraryClients::default();
    let out =
        resolve_lyrics(db, lyrics, &mut servers, Some(&r), artist, title, None, None, false).await;
    matches!(out.resolved, Resolved::Words(_))
}

/// Look for one track's words **now**, LRCLIB included, because somebody asked.
///
/// The backfill's pace — eight tracks a pass, newest first — is right for
/// a queue running on its own and wrong for the one track a person is looking
/// at, which may be hours down it. This is the button behind that.
///
/// **A deliberate press is not a page load, and that is the whole argument for
/// asking LRCLIB here.** The reader's own load path stays library-only for
/// exactly that reason: a refresh, a bot or a second tab must not be able to
/// drive requests at a free service. What bounds this one is structural rather
/// than a policy nobody enforces — [`crate::lyrics::LyricsClient::pace`] spaces
/// every outbound call across callers, so a held-down button spends requests at
/// the rate the docs sanction rather than as fast as it can be clicked.
///
/// It **bypasses the miss tombstone**, which is what "force" means: LRCLIB fills
/// its own gaps, so "nobody had this a fortnight ago" is exactly the answer a
/// person is entitled to re-ask. It does **not** displace words already held —
/// there is nothing to force there, and *Pick a different match* is the control
/// for that, which already exists and does not spend a fetch on the answer it
/// already has.
pub async fn lyrics_now(
    db: &Database,
    lyrics: &crate::lyrics::LyricsClient,
    user_id: i64,
    artist: &str,
    title: &str,
    album: Option<&str>,
    duration: Option<i64>,
) -> LyricOutcome {
    let lib = db
        .library_ref_for_track(user_id, title, artist)
        .await
        .or_warn("lyrics_now: library_ref_for_track")
        .flatten();
    let mut servers = LibraryClients::default();
    resolve_lyrics(db, lyrics, &mut servers, lib.as_ref(), artist, title, album, duration, true)
        .await
}

/// The language a lookup concluded, or `None` when it concluded nothing.
///
/// No language is not a failure and not a reason to write anything: the row
/// keeps whatever it had, and the MusicBrainz tier or the default still gets
/// its turn.
fn language_from(found: &crate::lyrics::Found) -> Option<String> {
    match found {
        crate::lyrics::Found::Instrumental => Some(crate::language::INSTRUMENTAL.to_string()),
        crate::lyrics::Found::Lyrics { language, .. } => language.clone(),
        crate::lyrics::Found::Missing => None,
    }
}

/// What to call a server's lyrics in the reader. Their name, not "Library" —
/// "your Plex" is a different statement from "LRCLIB" and worth making.
fn library_label(source_name: &str) -> &'static str {
    match source_name.to_ascii_lowercase().as_str() {
        "plex" => "Plex",
        "jellyfin" => "Jellyfin",
        "emby" => "Emby",
        _ => "Library",
    }
}

/// Media-server clients built once per pass and reused.
///
/// Several tracks in a batch usually come off the *same* server, and building a
/// client means reading and decrypting its credentials. A source that has gone
/// away is remembered as absent so it is not looked up again on every track.
#[derive(Default)]
pub struct LibraryClients {
    seen: std::collections::HashMap<
        i64,
        Option<(String, String, String, crate::sources::egress::Egress)>,
    >,
}

impl LibraryClients {
    /// `(kind, url, credential)` for a source, or `None` if it cannot be used.
    async fn creds(
        &mut self,
        db: &Database,
        source_ref: i64,
        user_id: i64,
    ) -> Option<&(String, String, String, crate::sources::egress::Egress)> {
        if !self.seen.contains_key(&source_ref) {
            let got = match db.get_source(user_id, source_ref).await {
                Ok(Some(src)) if src.enabled && src.egress().check_url(&src.url).is_ok() => {
                    let kind = src.kind.to_ascii_lowercase();
                    let cred = match kind.as_str() {
                        "jellyfin" | "emby" => src.credential("api_key"),
                        _ => src.credential("token"),
                    };
                    cred.map(|c| (kind, src.url.clone(), c, src.egress()))
                }
                _ => None,
            };
            self.seen.insert(source_ref, got);
        }
        self.seen.get(&source_ref).and_then(|o| o.as_ref())
    }

    async fn fetch(
        &mut self,
        db: &Database,
        r: &crate::db::LibraryRef,
    ) -> Option<(Option<String>, Option<String>)> {
        let item = crate::server::artwork::remote_item_id(&r.source_name, &r.source_id)?;
        let (kind, url, cred, egress) = self.creds(db, r.source_ref, r.user_id).await?.clone();
        let got = match kind.as_str() {
            "jellyfin" => {
                crate::sources::mediabrowser::MediaBrowserSource::jellyfin(
                    url,
                    cred,
                    String::new(),
                    egress,
                )
                .fetch_lyrics(&item)
                .await
            }
            "emby" => {
                crate::sources::mediabrowser::MediaBrowserSource::emby(
                    url,
                    cred,
                    String::new(),
                    egress,
                )
                .fetch_lyrics(&item)
                .await
            }
            "plex" => {
                crate::sources::plex::PlexSource::with_filters(
                    url,
                    cred,
                    crate::sources::plex::PlexFilters::default(),
                    egress,
                )
                .fetch_lyrics(&item)
                .await
            }
            _ => return None,
        };
        match got {
            Ok(v) => v,
            Err(e) => {
                // A server that is off is an ordinary state, not an incident.
                tracing::debug!("🎤 library lyrics unavailable from {}: {e}", r.source_name);
                None
            }
        }
    }
}

/// Resolve release years for up to `batch` listens, using at most `mb_budget`
/// MusicBrainz lookups. `fetch_metadata` checks its own SQLite cache first, so
/// a listen whose metadata was already fetched costs nothing.
///
/// A listen with no known release date is stored as year `0` rather than left
/// NULL — otherwise every pass would retry the same unresolvable rows forever
/// and never reach the rest. The decade query filters those out.
pub async fn backfill_release_years(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    let rows = match db.scrobbles_needing_release_year(batch).await {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    let mut budget = mb_budget;

    for (id, title, artist, album) in rows {
        if budget <= 0 {
            break;
        }
        budget -= 1;

        let year = match mb.fetch_metadata(&title, &artist, album.as_deref()).await {
            Ok(meta) => meta.release_date.as_deref().and_then(parse_year).unwrap_or(0),
            Err(_) => 0,
        };
        if db.set_scrobble_release_year(id, year).await.is_ok() {
            done += 1;
        }
    }
    done
}

/// Ask when each release's album came out and which labels put it out, for the
/// releases most listens name first. One lookup a release, answered for
/// everybody and for good.
pub async fn backfill_releases(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    use std::sync::atomic::{AtomicI64, Ordering};
    // Once nothing is left, new listens can wait ten minutes for the next look.
    static CAUGHT_UP: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    if now - CAUGHT_UP.load(Ordering::Relaxed) < 600 {
        return 0;
    }
    let Some(wanted) =
        db.releases_to_ask(batch).await.or_warn("backfill_releases: releases_to_ask")
    else {
        return 0;
    };
    if wanted.is_empty() {
        CAUGHT_UP.store(now, Ordering::Relaxed);
    }
    let (mut done, mut budget) = (0usize, mb_budget);
    for mbid in wanted {
        // Something that is no MBID has no answer, and asking would fail every
        // round with the rest of the queue behind it.
        let shaped = mbid.len() == 36 && mbid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        let issue = if !shaped {
            Some(Default::default())
        } else {
            match mb.release_issue(&mbid, budget > 0 && mb.refuses().is_none()).await {
                Ok(f) => {
                    budget -= i64::from(f.asked());
                    f.into_value()
                }
                Err(e) => {
                    debug!("💿 release dates: MusicBrainz did not answer: {e}");
                    break;
                }
            }
        };
        let Some(issue) = issue else { break };
        if db.store_release_issue(&mbid, &issue).await.or_warn("store_release_issue").is_some() {
            done += 1;
        }
    }
    done
}

/// Fill in the ISRC for listens that have none.
///
/// Keyed on the **recording MBID**, so this only reaches listens MusicBrainz has
/// already identified — 90% of a real history, and the ones a playlist push is
/// most likely to want. A listen with no recording MBID is left alone rather
/// than name-searched: the other backfills already resolve those, and this pass
/// will pick them up once they have one.
///
/// One request per *recording*, not per listen, and cached — so a track played
/// fifty times costs one lookup and one write that covers all fifty rows.
///
/// `''` is written when MusicBrainz has no ISRC for the recording, which is a
/// real answer and a common one. Without that tombstone the row would be
/// re-queued forever against a rate-limited service.
///
/// One resolution updates **every** listen of the same track, because a song
/// played fifty times is fifty rows sharing one recording and one ISRC.
/// Give imported listens a recording MBID.
///
/// **The gap this closes.** A recording MBID is written in one place —
/// `pipeline::flush_pending` — and that only ever sees `status = 'pending'`
/// listens on their way to a sink. An imported listen is `'imported'`, so it
/// never got one, and nothing else wrote the column. On a 92%-imported history
/// that left most of the listening with no MBID *permanently* — and every other
/// backfill that keys off a recording (ISRC, work-language, release year) is
/// therefore excluded from it. This is the one that unblocks the others, which
/// is why it should run before them rather than beside them.
///
/// **A wrong MBID is worse than none, so a match is checked.** `fetch_metadata`
/// searches by name with `limit=1` against a ranking MusicBrainz does not
/// promise is stable — the trap already recorded for recording-level tags. An
/// unchecked result would write a confident wrong id onto every play of the
/// track and then poison the ISRC and language lookups downstream, none of
/// which would error. So the answer has to *agree* with the question:
/// `artist_matches` on the artist, and the same fold on the title after the
/// trailing qualifier is stripped, since a search for "Xtal" legitimately
/// answers "Xtal (Remastered)".
///
/// A miss costs nothing twice: `fetch_metadata` keeps its own negative cache,
/// and `tracks_needing_recording_mbid` reads it so a batch is not spent on
/// tracks that have already been asked about.
pub async fn backfill_recording_mbids(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    // Over-fetch, then drop the ones already asked about. That filter cannot
    // be a SQL join: `musicbrainz_cache` lives in the *client's* database
    // (`SQLITE_DB_PATH`), not the one holding the listens, so the two sets can
    // only meet in Rust. Without it every batch would be spent re-asking the
    // tracks MusicBrainz has already said it does not have, and the ones it
    // could answer would never come up.
    //
    // Page by page until the batch is full. One page of the newest was all it
    // read once, so a hundred recent tracks MusicBrainz does not have kept
    // every older one from ever being asked about.
    let page = batch * 4;
    let mut asked = None;
    let mut rows = Vec::new();
    let mut offset = 0;
    while (rows.len() as i64) < batch {
        let Ok(found) = db.tracks_needing_recording_mbid(page, offset).await else { return 0 };
        let last = (found.len() as i64) < page;
        if !found.is_empty() && asked.is_none() {
            asked = Some(mb.negative_track_keys().await);
        }
        rows.extend(found.into_iter().filter(|(t, a, _)| {
            let key = (t.trim().to_lowercase(), a.trim().to_lowercase());
            !asked.as_ref().is_some_and(|s| s.contains(&key))
        }));
        if last {
            break;
        }
        offset += page;
    }
    rows.truncate(batch as usize);

    let mut done = 0usize;
    let mut budget = mb_budget;

    for (title, artist, album) in rows {
        if budget == 0 {
            break;
        }
        budget -= 1;
        // A carrier for the lookup, not a listen: nothing here is ever stored
        // as a play. `enrich_play` reads the title and artist and writes the
        // ids back onto it.
        let mut play =
            Play::new(title.clone(), artist.clone(), 0, String::new(), "mbid-backfill".to_string());
        if !crate::engine::enrichment::enrich_play(mb, &mut play, album.as_deref()).await {
            continue;
        }
        let Some(found) = play.mbid_recording.as_deref() else { continue };
        if found.trim().is_empty() {
            continue;
        }
        if !answers_the_question(&title, &artist, &play) {
            debug!(
                "MBID backfill: refused {} — {} (MusicBrainz answered a different track)",
                artist, title
            );
            continue;
        }
        match db.set_recording_mbid_for_track(&title, &artist, &play).await {
            Ok(n) if n > 0 => done += 1,
            _ => {}
        }
    }
    done
}

/// Does the answer describe the track that was asked about?
///
/// The gate is on the *names MusicBrainz returned*, which on a fresh lookup are
/// its own canonical spellings rather than the query. `artist_matches` is the
/// codebase's single answer to "same performer?"; the title is folded with
/// `normalise_artist`, which is the same question asked of a different field —
/// the reuse `playlists::pick` already makes — and the trailing qualifier is
/// stripped because a search for "Xtal" answering "Xtal (Remastered 2008)" is
/// the *right* recording under a longer name.
fn answers_the_question(title: &str, artist: &str, play: &Play) -> bool {
    if !crate::db::artist_matches(&play.artist, artist) {
        return false;
    }
    let fold = |t: &str| crate::db::normalise_artist(crate::playlists::without_qualifier(t));
    let (want, got) = (fold(title), fold(&play.title));
    !want.is_empty() && (want == got || got.starts_with(&want) || want.starts_with(&got))
}

pub async fn backfill_isrc(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    let rows = match db.scrobbles_needing_isrc(batch).await {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    let mut budget = mb_budget;

    for (mbid, title, artist) in rows {
        if budget <= 0 {
            break;
        }
        budget -= 1;

        let isrc = match mb.fetch_recording_isrcs(&mbid).await {
            // The first is as good as any: several ISRCs on one recording are
            // the same performance issued in different territories, and each
            // one identifies it.
            Ok(list) => list.first().cloned().unwrap_or_default(),
            // A failed request is not an answer. Leaving the row NULL means it
            // is asked again next pass, where writing the tombstone would
            // retire it permanently on the strength of a network blip.
            Err(_) => continue,
        };
        if let Ok(n) = db.set_scrobble_isrc(&title, &artist, &isrc).await {
            if n > 0 {
                done += 1;
            }
        }
    }
    done
}

/// Fill in genres for listens that have none.
///
/// Costs nothing new: `fetch_metadata` has always returned genres and the cache
/// has always stored them — they were simply never written onto the listen, so
/// a history that had been fully enriched already has every answer sitting in
/// `mb_cache` and this pass resolves it without a single API call.
///
/// A listen MusicBrainz has no tags for is recorded as `''` rather than left
/// NULL, so it isn't re-asked forever — the same tombstone `artwork_url` and
/// `caa_id = -1` use.
pub async fn backfill_genres(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    let rows = match db.scrobbles_needing_genres(batch).await {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    let mut budget = mb_budget;

    for (id, title, artist, album) in rows {
        if budget <= 0 {
            break;
        }

        // The recording's own tags are the precise answer when they exist, and
        // cost nothing on an enriched history — this is the same cached lookup
        // the language and release-year passes already made.
        let mut genres = match mb.fetch_metadata(&title, &artist, album.as_deref()).await {
            Ok(meta) => meta.genres,
            Err(_) => Vec::new(),
        };

        // Most recordings have none. Fall back to the artist's tags, which are
        // both better populated and stable — see `fetch_artist_tags`. Cached
        // per artist, so a library of one artist's records costs one lookup,
        // not one per listen, and only a real API call spends budget.
        if genres.is_empty() {
            genres = match db.artist_genres(&artist).await {
                Ok(Some(cached)) => cached,
                _ => {
                    budget -= 1;
                    let fetched = mb.fetch_artist_tags(&artist).await.unwrap_or_default();
                    // Written even when empty, so an artist MusicBrainz has
                    // nothing for isn't re-asked on every pass.
                    let _ = db.set_artist_genres(&artist, &fetched).await;
                    fetched
                }
            };
        }

        if db.set_scrobble_genres(id, &genres).await.is_ok() {
            done += 1;
        }
    }
    done
}

/// MusicBrainz dates are `YYYY`, `YYYY-MM`, or `YYYY-MM-DD`.
fn parse_year(date: &str) -> Option<i32> {
    let y: i32 = date.get(..4)?.parse().ok()?;
    (1000..=2999).contains(&y).then_some(y)
}

/// How long a release waits after a provider had no cover for it.
pub const ARTWORK_MISS_RETRY_SECS: i64 = 30 * 86_400;
/// …after MusicBrainz could not be asked or did not answer (a refusal for
/// want of `MUSICBRAINZ_CONTACT`, an open breaker, a timeout).
const MUSICBRAINZ_FAILURE_RETRY_SECS: i64 = 6 * 3_600;
/// …after Deezer failed (a rate limit, a timeout).
const DEEZER_FAILURE_RETRY_SECS: i64 = 3_600;

/// Fill in cover art for listens that have none, cheapest provider first.
///
/// Deezer is tried before MusicBrainz because it needs no auth and imposes no
/// one-per-second limit, so a large backfill finishes in minutes rather than
/// hours — and every hit is one fewer request aimed at a free public service.
/// MusicBrainz/Cover Art Archive remains the fallback for everything Deezer
/// doesn't carry, which is most of the obscure end of a collection.
///
/// **Once per release, and a miss is remembered (#106).** This used to ask
/// per *listen*, so an album played a hundred times was a hundred Deezer
/// searches, and a listen Deezer missed was searched again every pass for as
/// long as MusicBrainz's budget ran out first. Now the first listen of a
/// release asks and `artwork_lookups` keeps the answer — a cover, "none
/// anywhere", or when each provider may be asked again — and every other
/// listen of it reads that.
///
/// A listen is tombstoned (`artwork_url = ''`) only when MusicBrainz
/// *answered* that it has nothing. A MusicBrainz that was not asked —
/// refused for want of a contact, its breaker open, a timeout — says nothing
/// about the record, and tombstoning on it is how an instance without
/// `MUSICBRAINZ_CONTACT` came to mark its whole history "no artwork".
///
/// With lookups switched off (`metadata::lookups_enabled`) only what needs no
/// request runs: a library listen's own cover, a Cover Art Archive id already
/// held.
pub async fn backfill_artwork(
    db: &Database,
    mb: &MusicBrainzClient,
    providers: &[Box<dyn ArtworkProvider>],
    batch: i64,
    mb_budget: i64,
) -> usize {
    let lookups = crate::metadata::lookups_enabled(db).await;
    let now = chrono::Utc::now().timestamp();
    let rows = match db.scrobbles_needing_artwork(batch, now, lookups).await {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    let mut budget = mb_budget;

    for row in rows {
        let id = row.id;
        // 0a. Came from the user's own media server — the proxy can serve the
        //     cover of the exact file that was played, with no lookup at all and
        //     nothing asked of a third party. Always the best answer available.
        // ponytail: written without checking the image resolves, and
        // `artwork_url` is this queue — so a library item with genuinely no
        // cover is stuck here and never reaches Deezer or MusicBrainz. Verify by
        // fetching once (or have the proxy's 404 path re-queue the row) if that
        // turns out to be common; media servers almost always have album art.
        // The list is `db::LIBRARY_ART_SOURCES`; keep the two in step.
        if matches!(
            row.source_name.as_str(),
            "navidrome" | "Plex" | "plex" | "jellyfin" | "Jellyfin" | "emby" | "Emby"
        ) {
            let url = format!("/api/v1/art/{id}");
            if db.set_scrobble_artwork(id, &url, None, None).await.is_ok() {
                done += 1;
                continue;
            }
        }

        // 0b. Already have a Cover Art Archive id from earlier enrichment — build
        //    the URL from it rather than asking anyone anything.
        if let (Some(cid), Some(mbid)) =
            (row.caa_id.filter(|c| *c > 0), row.caa_release_mbid.as_deref())
        {
            let url = caa_url(mbid, cid);
            if db.set_scrobble_artwork(id, &url, None, None).await.is_ok() {
                done += 1;
            }
            continue;
        }

        if !lookups {
            continue;
        }

        // 0c. Another listen of this release already asked.
        let (ak, rk) = (row.artist_key.as_str(), row.release_key.as_str());
        // A failed read is not "never asked": asking again is the very thing
        // this record exists to prevent, so the listen waits for the next pass.
        let Some(known) = db.artwork_lookup(ak, rk).await.or_warn("remembered artwork lookup")
        else {
            continue;
        };
        let mut known = known.unwrap_or_default();
        if let Some(url) = known.url.as_deref() {
            if db
                .set_scrobble_artwork(id, url, known.caa_id, known.caa_release_mbid.as_deref())
                .await
                .is_ok()
            {
                done += 1;
            }
            continue;
        }

        // 1. Providers that cost MusicBrainz nothing (Deezer today), unless
        //    this release is waiting out an earlier miss there.
        let mut deezer_failed = false;
        if known.deezer_after.is_none_or(|t| t <= now) {
            let mut found = None;
            for p in providers {
                match p.lookup(&row.artist, &row.title, row.album.as_deref()).await {
                    Ok(Some(f)) if !f.is_empty() => {
                        found = Some(f);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        deezer_failed = true;
                        crate::heartbeat::error(
                            crate::heartbeat::Worker::Artwork,
                            format!("{}: {e}", p.name()),
                        );
                        tracing::debug!("{} lookup failed for {}: {}", p.name(), row.artist, e);
                    }
                }
            }
            if let Some(found) = found {
                // Providers hand back an artist portrait alongside the cover; it
                // has nowhere to live on a listen, so it goes to the artist.
                if let Some(ref portrait) = found.artist_image_url {
                    let _ = db.upsert_artist(&row.artist, Some(portrait), None).await;
                }
                if let Some(url) = found.image_url {
                    crate::heartbeat::hit(crate::heartbeat::Worker::Artwork);
                    let memo = ArtworkLookup { url: Some(url.clone()), ..Default::default() };
                    let _ = db.remember_artwork(ak, rk, &memo).await;
                    if db.set_scrobble_artwork(id, &url, None, None).await.is_ok() {
                        done += 1;
                    }
                    continue;
                }
            }
            let after = now
                + if deezer_failed { DEEZER_FAILURE_RETRY_SECS } else { ARTWORK_MISS_RETRY_SECS };
            let memo = ArtworkLookup { deezer_after: Some(after), ..Default::default() };
            let _ = db.remember_artwork(ak, rk, &memo).await;
            known.deezer_after = Some(after);
        }

        // 2. MusicBrainz + Cover Art Archive, bounded by the rate limit. A
        //    release out of budget waits for the next pass without asking
        //    Deezer again: that miss is remembered above.
        if known.musicbrainz_after.is_some_and(|t| t > now) || budget <= 0 {
            continue;
        }
        budget -= 1;

        match mb.fetch_metadata(&row.title, &row.artist, row.album.as_deref()).await {
            Ok(mut meta) => {
                // A release identified without the Cover Art Archive being
                // asked: the local MusicBrainz database never asks it, and the
                // API path swallows a failed ask. Ask now, and a failure is a
                // failure, never "no cover" (#150: with the local database on,
                // every release Deezer lacked was tombstoned unasked).
                if meta.caa_id.is_none() {
                    if let Some(release) = meta.album_mbid.clone() {
                        match mb.cover_art(&release).await {
                            Ok(Some((cid, mbid))) => {
                                meta.caa_id = Some(cid);
                                meta.caa_release_mbid = Some(mbid);
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::debug!(
                                    "Cover Art Archive not asked about {} – {}: {e}",
                                    row.artist,
                                    row.title
                                );
                                let memo = ArtworkLookup {
                                    musicbrainz_after: Some(now + MUSICBRAINZ_FAILURE_RETRY_SECS),
                                    ..Default::default()
                                };
                                let _ = db.remember_artwork(ak, rk, &memo).await;
                                continue;
                            }
                        }
                    }
                }
                if let (Some(cid), Some(mbid)) =
                    (meta.caa_id.filter(|c| *c > 0), meta.caa_release_mbid.as_deref())
                {
                    crate::heartbeat::hit(crate::heartbeat::Worker::Artwork);
                    let url = caa_url(mbid, cid);
                    let memo = ArtworkLookup {
                        url: Some(url.clone()),
                        caa_id: Some(cid),
                        caa_release_mbid: Some(mbid.to_string()),
                        ..Default::default()
                    };
                    let _ = db.remember_artwork(ak, rk, &memo).await;
                    if db.set_scrobble_artwork(id, &url, Some(cid), Some(mbid)).await.is_ok() {
                        done += 1;
                    }
                } else {
                    crate::heartbeat::miss(crate::heartbeat::Worker::Artwork);
                    if settle_none(db, id, ak, rk, deezer_failed, now).await {
                        done += 1;
                    }
                }
            }
            Err(e) if crate::musicbrainz::is_no_results(&e) => {
                crate::heartbeat::miss(crate::heartbeat::Worker::Artwork);
                if settle_none(db, id, ak, rk, deezer_failed, now).await {
                    done += 1;
                }
            }
            Err(e) => {
                tracing::debug!(
                    "MusicBrainz not asked about {} – {}: {}",
                    row.artist,
                    row.title,
                    e
                );
                let memo = ArtworkLookup {
                    musicbrainz_after: Some(now + MUSICBRAINZ_FAILURE_RETRY_SECS),
                    ..Default::default()
                };
                let _ = db.remember_artwork(ak, rk, &memo).await;
            }
        }
    }
    done
}

/// MusicBrainz answered that it has no cover. With Deezer's own miss that is
/// "none anywhere", kept for the release and tombstoned on the listen; when
/// Deezer *failed* this pass instead, the release waits and Deezer is asked
/// again, since a failure is not a miss. True when the listen left the queue.
async fn settle_none(
    db: &Database,
    id: i64,
    artist_key: &str,
    release_key: &str,
    deezer_failed: bool,
    now: i64,
) -> bool {
    if deezer_failed {
        let memo = ArtworkLookup {
            musicbrainz_after: Some(now + ARTWORK_MISS_RETRY_SECS),
            ..Default::default()
        };
        let _ = db.remember_artwork(artist_key, release_key, &memo).await;
        return false;
    }
    let memo = ArtworkLookup { url: Some(String::new()), ..Default::default() };
    let _ = db.remember_artwork(artist_key, release_key, &memo).await;
    db.set_scrobble_artwork(id, "", None, None).await.is_ok()
}

fn caa_url(release_mbid: &str, caa_id: i64) -> String {
    format!("https://coverartarchive.org/release/{release_mbid}/{caa_id}-250.jpg")
}

/// A stored cover as an address: the listen's own URL, else the Cover Art
/// Archive one built from the ids enrichment left. `-1` is the tombstone for
/// "asked, nobody has one", which is why the id must be positive.
pub(crate) fn stored_cover(
    row: Option<(Option<String>, Option<i64>, Option<String>)>,
) -> Option<String> {
    let (url, caa_id, release) = row?;
    url.filter(|u| !u.is_empty()).or_else(|| match (caa_id, release) {
        (Some(id), Some(mbid)) if id > 0 && !mbid.is_empty() => {
            Some(format!("https://coverartarchive.org/release/{mbid}/{id}-500.jpg"))
        }
        _ => None,
    })
}

/// The lyrics queue walked end to end against a stub LRCLIB, shared by the
/// SQLite test below and the Postgres one in `db::pg_live` (#150).
#[cfg(test)]
pub(crate) mod lyrics_queue_check {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// An LRCLIB that has nothing: every lookup is a 404, and each is counted.
    async fn empty_lrclib() -> (String, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let count = count.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    if sock.read(&mut buf).await.unwrap_or(0) > 0 {
                        count.fetch_add(1, Ordering::SeqCst);
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    }
                });
            }
        });
        (format!("http://{addr}"), asked)
    }

    /// Newest first, and a pass that never re-reads what it has asked about.
    ///
    /// Thirty tracks played once, newest last, and an old favourite played
    /// five times before all of them. The twenty newest are already answered
    /// with a miss, which is the stall from #150: before, every pass re-read
    /// the same answered window and asked about nothing.
    pub(crate) async fn walk(db: &Database, lyrics_pool: sqlx::Pool<crate::db::Db>) {
        let uid = db.setup_admin("tester", None, "not-a-real-hash").await.unwrap();
        let save = |title: String, ts: u64, n: usize| {
            let play = Play::new(title, "Lyrics Queue".into(), ts, format!("lq-{n}"), "t".into());
            async move {
                db.save_scrobble(
                    uid,
                    &play,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Default::default(),
                )
                .await
                .unwrap();
            }
        };
        for n in 0..5 {
            save("Old Favourite".into(), 1_600_000_000 + n as u64 * 600, n).await;
        }
        for i in 0..30u64 {
            save(format!("Track {i:02}"), 1_700_000_000 + i * 600, 100 + i as usize).await;
        }

        // Newest first, so the track played five times comes last.
        let all = db.tracks_wanting_language(100, 0).await.unwrap();
        let titles: Vec<&str> = all.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles.len(), 31, "{titles:?}");
        assert_eq!(&titles[..3], ["Track 29", "Track 28", "Track 27"]);
        assert_eq!(titles[30], "Old Favourite");
        let page = db.tracks_wanting_language(2, 3).await.unwrap();
        assert_eq!(page[0].title, "Track 26", "offset pages through the same order");

        let (base, asked) = empty_lrclib().await;
        let lyrics = crate::lyrics::LyricsClient::for_test(lyrics_pool, &base).await.unwrap();
        for i in 10..30 {
            lyrics.remember_miss("Lyrics Queue", &format!("Track {i:02}")).await;
        }

        // Budget 1, so a window is twenty tracks. The twenty answered ones
        // are left out before it is cut, so the first pass goes straight to
        // Track 09 and reads nothing it has asked about (#150).
        let first = backfill_lyrics(db, &lyrics, 1).await.unwrap();
        assert_eq!((first.waiting, first.settled), (11, 20), "{first:?}");
        assert_eq!(first.answered, 0, "no answered track is re-read: {first:?}");
        assert_eq!(first.asked, 1, "{first:?}");
        assert!(lyrics.cached("Lyrics Queue", "Track 09").await.is_some(), "Track 09 was asked");

        let second = backfill_lyrics(db, &lyrics, 1).await.unwrap();
        assert_eq!((second.asked, second.waiting, second.settled), (1, 10, 21), "{second:?}");
        assert!(lyrics.cached("Lyrics Queue", "Track 08").await.is_some(), "then Track 08");

        // Nine more passes reach the old favourite at the end.
        for _ in 0..9 {
            backfill_lyrics(db, &lyrics, 1).await.unwrap();
        }
        assert!(lyrics.cached("Lyrics Queue", "Old Favourite").await.is_some());
        assert_eq!(asked.load(Ordering::SeqCst), 11, "each unanswered track asked once");

        // Everything is answered now: a pass reads nothing and asks nothing.
        let idle = backfill_lyrics(db, &lyrics, 1).await.unwrap();
        assert_eq!(
            (idle.asked, idle.considered, idle.waiting, idle.settled),
            (0, 0, 0, 31),
            "{idle:?}"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 11);

        // A new listen goes to the head and is asked about on the next pass.
        save("Just Played".into(), 1_800_000_000, 999).await;
        let fresh = backfill_lyrics(db, &lyrics, 1).await.unwrap();
        assert_eq!(fresh.asked, 1, "{fresh:?}");
        assert!(lyrics.cached("Lyrics Queue", "Just Played").await.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn the_lyrics_backfill_walks_newest_first_past_answered_tracks() {
        let path = std::env::temp_dir().join(format!("td-lyrics-queue-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        let db = Database::new(
            &format!("sqlite:{}", path.display()),
            std::sync::Arc::new(crate::crypto::SecretBox::test_key()),
        )
        .await
        .unwrap();
        // On SQLite the lyrics cache lives in its own database; a second file
        // stands in for it.
        let aux =
            std::env::temp_dir().join(format!("td-lyrics-queue-cache-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", aux.display(), suffix));
        }
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new().filename(&aux).create_if_missing(true),
            )
            .await
            .unwrap();
        super::lyrics_queue_check::walk(&db, pool).await;
    }

    fn answered(title: &str, artist: &str) -> Play {
        let mut p = Play::new(title.into(), artist.into(), 0, String::new(), "t".into());
        p.mbid_recording = Some("some-mbid".into());
        p
    }

    /// The gate on what the MBID backfill is allowed to write.
    ///
    /// `fetch_metadata` searches by name with `limit=1` against a ranking
    /// MusicBrainz does not promise is stable. Accepting whatever comes back
    /// would write a confident wrong id onto **every play** of a track and then
    /// poison the ISRC and work-language lookups that key off it — none of
    /// which would error. The answer has to agree with the question.
    #[test]
    fn a_backfilled_mbid_has_to_answer_the_question_that_was_asked() {
        // The ordinary case.
        assert!(answers_the_question("Xtal", "Aphex Twin", &answered("Xtal", "Aphex Twin")));

        // A longer name for the same recording is the *right* answer: a search
        // for "Xtal" legitimately comes back with the remaster.
        assert!(answers_the_question(
            "Xtal",
            "Aphex Twin",
            &answered("Xtal (Remastered 2008)", "Aphex Twin")
        ));

        // Spelling and punctuation fold, the way they do everywhere else.
        assert!(answers_the_question(
            "Coeur de pirate",
            "Coeur de pirate",
            &answered("Cœur de pirate", "Cœur de pirate")
        ));

        // A different song by the right artist is the failure that matters —
        // it looks entirely plausible and is wrong on every play of the track.
        assert!(!answers_the_question("Xtal", "Aphex Twin", &answered("Ageispolis", "Aphex Twin")));

        // And a different artist, which is what a fuzzy search returns when it
        // has nothing: the trap `find_artist` already documents.
        assert!(!answers_the_question("Xtal", "Aphex Twin", &answered("Xtal", "Arkells")));

        // Nothing to compare against is a refusal, not a pass.
        assert!(!answers_the_question("", "Aphex Twin", &answered("Xtal", "Aphex Twin")));
    }
}

/// Apply MusicBrainz's credit to listens that know their recording.
///
/// One lookup per *recording* (cached, so a track played fifty times costs one
/// request and an already-asked recording costs none), applied to every listen
/// of it under the guards in `db::credits`. A failed request is not an answer:
/// the recording stays queued and is asked again next pass.
///
/// Then two passes that need no new requests for listens already credited: one
/// artist MBID's spellings fold into one artist, and band membership is looked
/// up for the most-credited artists, a few per pass.
pub async fn backfill_credits(
    db: &Database,
    mb: &MusicBrainzClient,
    batch: i64,
    mb_budget: i64,
) -> usize {
    let mut credited = 0usize;
    let mut budget = mb_budget;
    // **Shared, not first-come.** Recording credits take at most half the
    // lookups and the release pass leaves two for the album-first lookup (one
    // search and one tracklist): with ~47,000 credited-but-unasked recordings
    // in the household history, a first-come budget starved the two queues
    // behind it for days (2026-11-04). What one queue leaves unused flows on.
    let album_reserve = 2.min(mb_budget);
    for mbid in db
        .recordings_needing_credits(batch)
        .await
        .or_warn("backfill_credits: recordings_needing_credits")
        .unwrap_or_default()
    {
        if budget <= mb_budget / 2 {
            break;
        }
        budget -= 1;
        let Ok(credits) = mb.fetch_recording_credits(&mbid).await else { continue };
        if let Ok((n, _)) = db.apply_recording_credits(&mbid, &credits).await {
            credited += n as usize;
        }
    }

    // The record's own credit and its release group, by release MBID — what an
    // album is filed under on a box set or a soundtrack.
    for mbid in db
        .releases_needing_info(batch)
        .await
        .or_warn("backfill_credits: releases_needing_info")
        .unwrap_or_default()
    {
        if budget <= album_reserve {
            break;
        }
        budget -= 1;
        let Ok(info) = mb.fetch_release_info(&mbid).await else { continue };
        let _ = db.apply_release_info(&mbid, &info).await;
    }

    // Album-first: listens with no recording MBID at all, found through the
    // release that carries the name the source sent. See `album_first`.
    for (artist, album) in db
        .albums_needing_lookup(batch.min(3))
        .await
        .or_warn("backfill_credits: albums_needing_lookup")
        .unwrap_or_default()
    {
        if budget < 2 {
            break;
        }
        album_first(db, mb, &artist, &album, &mut budget).await;
    }

    // Every name MusicBrainz knows an artist by (#154), for the artists
    // credited under more than one spelling or named outside the Latin
    // script. A scan of the credits table, so only while it finds work, or
    // every ten minutes.
    static LAST_NAMES: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let mut named = 0usize;
    let now = chrono::Utc::now().timestamp();
    if budget > 0 && now - LAST_NAMES.load(std::sync::atomic::Ordering::Relaxed) > 600 {
        let wanted = db
            .artists_needing_names(budget as usize)
            .await
            .or_warn("backfill_credits: artists_needing_names")
            .unwrap_or_default();
        if wanted.is_empty() {
            LAST_NAMES.store(now, std::sync::atomic::Ordering::Relaxed);
        }
        for mbid in wanted {
            match mb.artist_names(&mbid, budget > 0).await {
                Ok(f) => {
                    if f.asked() {
                        budget -= 1;
                    }
                    if let Some(n) = f.into_value() {
                        if db.store_artist_names(&mbid, &n).await.is_ok() {
                            named += 1;
                        }
                    }
                }
                Err(_) => break,
            }
        }
    }

    // Cheap — one grouped read of the credits table — but not free, so not
    // on every pass: only when this one changed something, or hourly.
    static LAST_UNIFY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    if credited > 0
        || named > 0
        || now - LAST_UNIFY.load(std::sync::atomic::Ordering::Relaxed) > 3600
    {
        LAST_UNIFY.store(now, std::sync::atomic::Ordering::Relaxed);
        if let Ok(n) = db.unify_artist_spellings().await {
            if n > 0 {
                debug!("🎼 Folded {n} artist credits onto one spelling per MusicBrainz id");
            }
        }
        // One artist under several names (#154), then the credits written
        // under an alias since — a re-credit, an import, the sanitiser.
        db.group_artist_names(None).await.or_warn("backfill_credits: group_artist_names");
        if let Ok(n) = db.apply_artist_aliases(None).await {
            if n > 0 {
                debug!("🎭 Moved {n} artist credits onto the name they are counted under");
            }
        }
        // Loves and liner notes on an album follow it onto its album artist.
        if let Ok((moved, left)) = db.migrate_album_entities().await {
            if moved > 0 {
                tracing::info!("💿 Moved {moved} album loves/notes onto their album artist");
            }
            if !left.is_empty() {
                tracing::info!(
                    "💿 {} album loves/notes left on their old key — their listens name more \
                     than one album artist: {}",
                    left.len(),
                    left.join("; ")
                );
            }
        }
    }

    // Band membership, for the "Member of" / "Members" links on artist pages.
    // Read from the cache by the page; asked for here, never by a page.
    let mut asked = 0;
    for mbid in db
        .credited_artist_mbids(200)
        .await
        .or_warn("backfill_credits: credited_artist_mbids")
        .unwrap_or_default()
    {
        if budget <= 0 || asked >= 4 {
            break;
        }
        if mb.cached_artist(&mbid).await.is_some() {
            continue;
        }
        budget -= 1;
        asked += 1;
        let _ = mb.fetch_artist(&mbid).await;
    }
    credited
}

/// What the album-first lookup found for one album.
#[derive(Debug)]
enum AlbumOutcome {
    /// An edition whose tracklist holds the listens: write it.
    Found(crate::musicbrainz::ReleaseTracks),
    /// Close, not sure: a person chooses (`match_reviews`).
    Review(Vec<crate::db::reviews::ReviewCandidate>),
    /// Every candidate was asked and none fits.
    Miss,
    /// A request failed or the budget ran out: ask again next pass.
    Later,
}

/// Look one album up by its release, the way a person would.
///
/// 1. As sent: a search, then up to three exact-score editions with the same
///    title, keeping the one whose tracklist holds most of the listens.
/// 2. If no edition has that exact title, again with the edition decoration
///    off ("I (Original Motion Picture Soundtrack)" → "I") and the primary
///    artist alone. An edition differing from the sent name only by
///    decoration counts as the same title; one that holds at least half the
///    listens is written.
/// 3. Anything closer than [`crate::matcher::SHOW`] that did not get there —
///    a near title, an edition holding too few of the titles — is a review,
///    never applied on its own. Nothing close is a miss, as before.
async fn album_first(
    db: &crate::db::Database,
    mb: &crate::musicbrainz::MusicBrainzClient,
    artist: &str,
    album: &str,
    budget: &mut i64,
) {
    use crate::matcher::{credited, name_similarity, strip_decorations, SHOW};
    let titles = db
        .album_lookup_titles(artist, album)
        .await
        .or_warn("backfill_credits: album_lookup_titles")
        .unwrap_or_default();
    let sent = crate::db::strip_featuring(album);
    let wanted = crate::db::normalise_artist(sent);

    let mut searches: Vec<(String, String)> = vec![(sent.to_string(), artist.to_string())];
    let core = strip_decorations(sent).0;
    let primary = credited(artist).into_iter().next().unwrap_or_else(|| artist.to_string());
    if crate::matcher::key(&core) != crate::matcher::key(sent) || primary != artist {
        searches.push((core, primary));
    }

    let mut outcome = AlbumOutcome::Miss;
    let mut near: Vec<(crate::musicbrainz::ReleaseHit, f64, usize)> = Vec::new();
    'searches: for (pass, (q_album, q_artist)) in searches.iter().enumerate() {
        if *budget <= 0 {
            outcome = AlbumOutcome::Later;
            break;
        }
        *budget -= 1;
        let Ok(hits) = mb.search_releases(q_album, q_artist).await else {
            outcome = AlbumOutcome::Later;
            break;
        };
        let mut editions = Vec::new();
        for h in hits {
            let exact = crate::db::normalise_artist(crate::db::strip_featuring(&h.title)) == wanted;
            let sim = if exact { 1.0 } else { name_similarity(sent, &h.title) };
            if (pass == 0 && exact && h.score >= 100) || (pass > 0 && sim >= 0.97) {
                editions.push(h);
            } else if sim >= SHOW && near.iter().all(|(n, _, _)| n.id != h.id) {
                near.push((h, sim, 0));
            }
        }
        let mut best: Option<(
            usize,
            crate::musicbrainz::ReleaseTracks,
            crate::musicbrainz::ReleaseHit,
        )> = None;
        for hit in editions.into_iter().take(3) {
            if *budget <= 0 {
                outcome = AlbumOutcome::Later;
                break 'searches;
            }
            *budget -= 1;
            let Ok(release) = mb.fetch_release_tracks(&hit.id).await else {
                outcome = AlbumOutcome::Later;
                break 'searches;
            };
            let n = crate::db::tracks_matched(&titles, &release);
            let whole = n == titles.len();
            if n > best.as_ref().map_or(0, |b| b.0) {
                best = Some((n, release, hit.clone()));
            } else if n > 0 {
                near.push((hit.clone(), 0.97, n));
            }
            if whole {
                break;
            }
        }
        if let Some((n, release, hit)) = best {
            // As sent, any match is written (the rule since v0.110). With the
            // edition tail off it is another edition until a person says
            // otherwise — a deluxe, live or soundtrack release, a remaster
            // from another country — so it goes to review, never onto the
            // listens (#163, 2026-12-16).
            if pass == 0 {
                outcome = AlbumOutcome::Found(release);
                break;
            }
            near.push((hit, 0.97, n));
        }
    }

    if matches!(outcome, AlbumOutcome::Miss) && !near.is_empty() {
        near.sort_by(|a, b| {
            b.2.cmp(&a.2).then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
        });
        let candidates = near
            .into_iter()
            .take(8)
            .map(|(h, sim, n)| {
                let mut why = Vec::new();
                if sim < 0.97 {
                    why.push(format!("title differs ({})", h.title));
                }
                if !titles.is_empty() {
                    why.push(format!("{n} of {} titles on its tracklist", titles.len()));
                }
                let held = if titles.is_empty() { 0.0 } else { n as f64 / titles.len() as f64 };
                crate::db::reviews::ReviewCandidate {
                    mbid: h.id,
                    title: h.title,
                    artist: h.artist,
                    album: None,
                    release_mbid: None,
                    date: h.date,
                    country: h.country,
                    format: h.format,
                    track_count: h.track_count,
                    length_secs: None,
                    score: (0.6 * sim + 0.4 * held).min(crate::matcher::ACCEPT - 0.01),
                    why,
                }
            })
            .collect();
        outcome = AlbumOutcome::Review(candidates);
    }

    match outcome {
        AlbumOutcome::Found(found) => {
            if let Ok((matched, _)) = db.apply_album_lookup(artist, album, Some(&found)).await {
                if matched > 0 {
                    debug!("💿 Found {matched} listens of \"{album}\" through its release");
                }
            }
        }
        AlbumOutcome::Review(candidates) => {
            if db
                .upsert_match_review("release", artist, Some(album), None, &candidates)
                .await
                .or_warn("album_first: upsert_match_review")
                .is_some()
            {
                let n = db
                    .mark_album_review(artist, album)
                    .await
                    .or_warn("album_first: mark_album_review")
                    .unwrap_or(0);
                debug!(
                    "💿 \"{album}\": {} close editions, {n} listens wait for a review",
                    candidates.len()
                );
            }
        }
        AlbumOutcome::Miss => {
            let _ = db.apply_album_lookup(artist, album, None).await;
        }
        AlbumOutcome::Later => {}
    }
}
