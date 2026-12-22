//! Entry points for the cargo-fuzz targets in `fuzz/`.
//!
//! Compiled only under `--cfg fuzzing`, which cargo-fuzz sets, so no other
//! build sees this module: the public API stays what `lib.rs` says and the
//! dead-code lint keeps working on the private modules.
//!
//! Each function takes the fuzzer's bytes and does all the work here, inside
//! the crate, so the parsers stay private. A panic is a finding. So is a failed
//! `assert!`: the asserts state what a parser promises in its doc comment, not
//! what it happens to do, and a counterexample to one is a bug in one of the
//! two.

use std::collections::HashMap;

use chrono_tz::Tz;

/// The body of `POST /1/submit-listens`, as the handler reads it.
///
/// Two inputs from one: the bytes as a whole body, and, when they parse as a
/// JSON object, as the `additional_info` of an otherwise valid listen.
/// `AdditionalInfo` promises that no field in that bag can fail a submission,
/// so the second must always deserialise.
pub fn submit_listens(data: &[u8]) {
    use crate::server::models::SubmitListensRequest;

    if let Ok(req) = serde_json::from_slice::<SubmitListensRequest>(data) {
        for listen in &req.payload {
            let _ = crate::server::ingest::prepare_quality(
                listen.track_metadata.additional_info.as_ref(),
            );
        }
    }

    let Ok(info) = serde_json::from_slice::<serde_json::Value>(data) else { return };
    if !info.is_object() {
        return;
    }
    let body = serde_json::json!({
        "listen_type": "single",
        "payload": [{
            "listened_at": 1_700_000_000,
            "track_metadata": {
                "artist_name": "Artist",
                "track_name": "Track",
                "additional_info": info,
            },
        }],
    });
    match serde_json::from_value::<SubmitListensRequest>(body) {
        Ok(req) => {
            let meta = &req.payload[0].track_metadata;
            let _ = crate::server::ingest::prepare_quality(meta.additional_info.as_ref());
        }
        Err(e) => panic!("an additional_info object failed the listen: {e}"),
    }
}

/// A Rockbox `.scrobbler.log`. The first byte picks the device zone.
///
/// `rockbox::parse` promises that a log declaring `#TZ/UTC` is taken at its
/// word whatever zone the caller passes, so two very different zones must give
/// the same rows.
pub fn rockbox_log(data: &[u8]) {
    use crate::rockbox;

    const ZONES: [Tz; 6] = [
        Tz::UTC,
        Tz::Europe__Berlin,
        Tz::America__St_Johns,
        Tz::Asia__Kolkata,
        Tz::Pacific__Chatham,
        Tz::Australia__Lord_Howe,
    ];
    let Some((&pick, rest)) = data.split_first() else { return };
    let text = String::from_utf8_lossy(rest);

    let _ = rockbox::looks_like_scrobbler_log(&text);
    let parsed = rockbox::parse(&text, ZONES[pick as usize % ZONES.len()]);
    let rows = text.lines().filter(|l| !l.trim().is_empty()).count();
    assert!(parsed.entries.len() + parsed.malformed <= rows, "more results than lines");

    if parsed.declared_tz == rockbox::LogTimezone::Utc {
        let a = rockbox::parse(&text, Tz::Pacific__Kiritimati);
        let b = rockbox::parse(&text, Tz::Pacific__Pago_Pago);
        assert_eq!(a.entries, b.entries, "a #TZ/UTC log moved with the device zone");
    }
}

/// A Spotify extended streaming history export: the input is cut on NUL bytes
/// into the export's files.
pub fn spotify_export(data: &[u8]) {
    let files: Vec<String> =
        data.split(|&b| b == 0).map(|f| String::from_utf8_lossy(f).into_owned()).collect();
    let parsed = crate::spotify::parse(&files);
    for e in &parsed.entries {
        let _ = crate::spotify::play_source_id(&e.title, e.timestamp);
    }
}

/// A service's own export (Apple Music, Google Takeout): the files of the
/// archive, cut at NUL bytes, whichever of the two they turn out to be.
pub fn service_export(data: &[u8]) {
    let files: Vec<crate::exports::File> = data
        .split(|&b| b == 0)
        .map(|f| crate::exports::File {
            name: "file".into(),
            text: String::from_utf8_lossy(f).into_owned(),
        })
        .collect();
    let zones = [None, Some(chrono_tz::Europe::Berlin)];
    for zone in zones {
        let Some(found) = crate::exports::read(&files, zone) else { return };
        for p in &found.plays {
            // Every play belongs to a group somebody can tick, and makes a
            // listen.
            assert!(found.groups.iter().any(|g| g.id == p.group), "{} has no group", p.group);
            let _ = p.listen(p.artist.as_deref().unwrap_or("Somebody"));
        }
    }
}

/// What a watched player answers: XML from a UPnP renderer, MPD's lines, and
/// the JSON of Lyrion and Music Assistant. Any device on the network can be
/// the one answering, so each reader has to survive anything.
pub fn player_answers(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    crate::sources::upnp::fuzz(&text);
    crate::sources::mpd::fuzz(&text);
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
        crate::sources::lyrion::fuzz(&v);
        crate::sources::music_assistant::fuzz(&v);
    }
}

/// What a radio station or receiver sends: a track list in any pack's shape, an
/// HLS playlist and the names inside a segment, a DAB multiplex, a pack.
pub fn radio_answers(data: &[u8]) {
    use crate::radio::{hls, packs, receiver, station};
    let text = String::from_utf8_lossy(data);
    let packs = packs::all();
    let judge = station::Judge::default();
    for feed in packs.stations.iter().filter_map(|s| s.now.as_ref()) {
        if let Ok(Some(on)) = feed.read(&text, 1_797_900_000) {
            judge.judge(&station::Said::text(on.title, "API"));
        }
    }
    if hls::cheapest_variant(&text).is_none() {
        hls::Follower::default().fresh(&hls::parse(&text));
    }
    let _ = hls::names_in(data);
    if let Ok(mux) = receiver::read_mux(&text) {
        for s in &mux.services {
            assert!(mux.service(&s.sid).is_some(), "{} is listed but not found", s.sid);
        }
    }
    let mut events = data.to_vec();
    while packs::next_event(&mut events).is_some() {}
    let _ = packs::parse(&text);
}

/// A liner note: shortcodes, the Markdown render, the export, the excerpt.
///
/// Every shortcode is resolved to a label and href built from the note's own
/// text with a quote and a script tag in them, the way a stranger's tagger can
/// write a track title. `render`'s output goes into the page with `{@html}`,
/// so no script may survive it.
pub fn liner_note(data: &[u8]) {
    use crate::notes;

    let Some((&max, rest)) = data.split_first() else { return };
    let Ok(src) = std::str::from_utf8(rest) else { return };

    let mut resolved = HashMap::new();
    for code in notes::scan(src) {
        let label = format!("{}\"><script>alert(1)</script>", code.target);
        let href = format!("/x?q=\"><script>{}</script>", code.target);
        resolved.insert(code.key(), notes::Resolved::link(label, href));
    }

    let html = notes::render(src, &resolved).to_ascii_lowercase();
    assert!(!html.contains("<script"), "a script survived the render: {html}");

    let _ = notes::export_markdown(src, &resolved);

    let name = notes::export_filename(src);
    assert!(!name.is_empty() && name.chars().count() <= 120);
    assert!(!name.contains(['/', '\\']), "a path separator in a filename: {name:?}");

    let max = max as usize;
    let cut = notes::excerpt(src, max);
    assert!(cut.chars().count() <= max + 1, "excerpt longer than asked: {cut:?}");
}

/// An artist credit, cut on the separators and normalised as both insert
/// paths do.
///
/// Lines after the first, when there are any, are the list a source sent
/// alongside the string.
pub fn artist_credit(data: &[u8]) {
    use crate::db;

    let Ok(text) = std::str::from_utf8(data) else { return };
    let mut lines = text.split('\n');
    let artist = lines.next().unwrap_or_default();
    let list: Vec<String> = lines.map(str::to_string).collect();

    let parts = db::split_credit(artist);
    let lower = artist.to_lowercase();
    for p in &parts {
        assert!(!p.is_empty() && p.trim() == p, "an untrimmed part: {p:?}");
        assert!(lower.contains(&p.to_lowercase()), "a part the string never named: {p:?}");
    }
    let names: Vec<&str> = parts.iter().map(String::as_str).collect();
    let _ = db::credit_covers(artist, &names);

    let mut play = crate::models::Play::new(
        "Track".into(),
        artist.into(),
        1_700_000_000,
        "fuzz".into(),
        "fuzz".into(),
    );
    if !list.is_empty() {
        play.artists = Some(list);
    }
    let _ = db::normalise_credit(&mut play);
}
