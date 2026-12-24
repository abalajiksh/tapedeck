//! Golden and property tests. Every fixture is synthetic: the shape of the
//! household sitting the spec names (60 listens, an anchor played four times
//! that closes it, a 13-track Tamil block, a split artist, a karaoke
//! version, a catalogue duplicate, no format data) without any of its data.

use super::*;

fn l(i: i64, artist: &str, title: &str, lang: Option<&str>) -> Listen {
    Listen {
        id: i,
        ts: 1_700_000_000 + i * 240,
        session_id: Some(1),
        artist: artist.into(),
        title: title.into(),
        album: Some(format!("{artist} album")),
        artists: vec![(crate::db::normalise_artist(artist), artist.into())],
        duration: Some(230),
        language: lang.map(str::to_string),
        genres: vec!["k-ballad".into()],
        year: Some(1988),
        ..Default::default()
    }
}

/// History: 400 listens of English pop a month earlier, by five artists.
fn history() -> Vec<Listen> {
    (0..400)
        .map(|i| {
            let mut x = l(i, &format!("Pop {}", i % 5), &format!("Song {}", i % 40), Some("eng"));
            x.ts = 1_697_000_000 + i * 600;
            x.genres = vec!["dance pop".into()];
            x.year = Some(2015);
            x
        })
        .collect()
}

fn golden() -> (Vec<Listen>, Vec<Skip>) {
    let mut s = Vec::new();
    for i in 0..60i64 {
        let x = match i {
            // the anchor: four plays, the last one closing the sitting
            10 | 25 | 50 | 59 => l(i, "이문세", "Gwanghwamun Ballad", Some("kor")),
            // the Tamil block, 35–47
            35..=47 => l(i, "Tamil Singer", &format!("Tamil {i}"), Some("tam")),
            20 => l(i, "Lee Moon Sae", "Old Light", Some("kor")),
            30 => l(i, "Avid Entertainment", "Everytime (Karaoke Version)", Some("eng")),
            _ => l(i, &format!("Ko {}", i % 7), &format!("Ko song {i}"), Some("kor")),
        };
        s.push(x);
    }
    // A two-second skip of the same title from another release, just before
    // index 40.
    let skips = vec![Skip {
        ts: s[40].ts - 5,
        listened_ms: Some(1500),
        title: "Tamil 40".into(),
        release: Some("Another release".into()),
    }];
    (s, skips)
}

fn run(ls: &[Listen], skips: &[Skip], hist: &[Listen]) -> Computed {
    let pos = Positions::default();
    let mut base = Baseline::new(chrono_tz::Tz::UTC, 30, true);
    base.advance(hist, &[], &pos, ls[0].ts);
    let mut split = HashMap::new();
    split.insert(
        crate::db::normalise_artist("Lee Moon Sae"),
        ("Lee Moon Sae".to_string(), 16, "이문세".to_string(), 191),
    );
    let ctx = SessionCtx {
        listens: ls,
        skips,
        started_at: ls[0].ts,
        ended_at: ls[ls.len() - 1].ts,
        base: &base,
        positions: &pos,
        loved: &HashSet::new(),
        split: &split,
        past: &[],
    };
    compute(&ctx)
}

#[test]
fn the_golden_sitting_reads_as_it_should() {
    let (ls, skips) = golden();
    let c = run(&ls, &skips, &history());
    let s = &c.stats;
    assert_eq!(s.n, 60);
    let a = s.attention.anchor.as_ref().expect("anchor");
    assert_eq!(
        (a.title.as_str(), a.count, a.is_closer, a.is_opener),
        ("Gwanghwamun Ballad", 4, true, false)
    );
    assert_eq!(a.positions, vec![10, 25, 50, 59]);
    let ch = s.flow.chapters.iter().find(|c| c.label_value == "tam").expect("Tamil chapter");
    assert_eq!((ch.start_idx, ch.end_idx, ch.n), (35, 47, 13));
    let kinds: Vec<&str> = s.hygiene.flags.iter().map(|f| f.kind.as_str()).collect();
    assert!(kinds.contains(&"split_artist"), "{kinds:?}");
    assert!(kinds.contains(&"suspect_version"), "{kinds:?}");
    assert!(kinds.contains(&"duplicate_catalogue"), "{kinds:?}");
    assert!(s.fidelity.lossless_share.suppressed, "no format data");
    assert_eq!(s.mode.as_deref(), Some("mix"));
    // Korean against an English history: a lift, and a headline for it.
    assert!(
        s.contrast.lifts.iter().any(|l| l.value == "Korean" && l.lift_a > 3.0),
        "{:?}",
        s.contrast.lifts
    );
    let ids: Vec<&str> = s.headlines.iter().map(|h| h.id.as_str()).collect();
    for want in ["H2", "H3", "H4", "H5", "H13"] {
        assert!(ids.contains(&want), "{want} missing from {ids:?}");
    }
    let h4 = s.headlines.iter().find(|h| h.id == "H4").unwrap();
    assert_eq!(h4.text, "Gwanghwamun Ballad played 4× and closed the session.");
    let h3 = s.headlines.iter().find(|h| h.id == "H3").unwrap();
    assert!(h3.text.contains("13 Tamil tracks in a row"), "{}", h3.text);
    assert!(s.contrast.typicality_a.get().unwrap() < 0.5, "unlike its history");
    assert_eq!(c.feature_vec.len(), VEC_DIM);
}

#[test]
fn the_same_input_gives_byte_identical_output() {
    let (ls, skips) = golden();
    let a = serde_json::to_string(&run(&ls, &skips, &history()).stats).unwrap();
    let b = serde_json::to_string(&run(&ls, &skips, &history()).stats).unwrap();
    assert_eq!(a, b);
}

#[test]
fn small_sittings_suppress_what_they_cannot_support() {
    let (ls, _) = golden();
    let c = run(&ls[..5], &[], &history());
    let s = &c.stats;
    assert!(s.flow.entropy.iter().all(|e| e.entropy.suppressed));
    assert!(s.contrast.typicality_a.suppressed);
    assert!(s.flow.chapters.is_empty());
    assert!(s.flow.arc.jsd.suppressed);
    assert!(s.flow.entropy[0].entropy.reason.as_deref().unwrap().starts_with("n=5"));
}

#[test]
fn a_sitting_like_its_history_is_typical() {
    let hist = history();
    let ls: Vec<Listen> = hist[..40]
        .iter()
        .enumerate()
        .map(|(i, x)| Listen { ts: 1_800_000_000 + i as i64 * 240, ..x.clone() })
        .collect();
    let c = run(&ls, &[], &hist);
    let t = c.stats.contrast.typicality_a.get().unwrap();
    assert!(t > 0.8, "{t}");
    // Every lift is near 1 against a history it was drawn from.
    assert!(c.stats.contrast.lifts.iter().all(|l| l.lift_a < 1.5), "{:?}", c.stats.contrast.lifts);
}

#[test]
fn an_album_played_in_order_is_an_album_session() {
    let ls: Vec<Listen> = (0..10)
        .map(|i| Listen {
            track_number: Some(i + 1),
            mbid_release: Some("rel".into()),
            album: Some("Record".into()),
            ..l(i, "Band", &format!("T{i}"), Some("eng"))
        })
        .collect();
    let c = run(&ls, &[], &history());
    assert_eq!(c.stats.attention.album_mode.as_deref(), Some("album"));
    assert_eq!(c.stats.mode.as_deref(), Some("album"));
    assert!(c.stats.headlines.iter().any(|h| h.text == "Album listening: Record front to back."));
}

#[test]
fn the_reader_pins_and_hides_headlines() {
    let mk =
        |id: &str| Headline { id: id.into(), text: id.into(), params: serde_json::Value::Null };
    let stored: Vec<Headline> =
        ["H2", "H3", "H4", "H5", "H6", "H8", "H13"].iter().map(|i| mk(i)).collect();
    let st = Standing {
        typicality_pct: Some(0.95),
        rank_length_year: Some(2),
        year: Some(2026),
        sessions_in_year: Some(40),
        ..Default::default()
    };
    let (shown, badge) = with_population(&stored, &st, &HeadlinePrefs::default());
    let ids: Vec<&str> = shown.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, ["H1", "H2", "H3", "H4", "H5"]);
    assert_eq!(badge.unwrap().id, "H13");
    let prefs = HeadlinePrefs {
        pinned: vec!["H10".into(), "H8".into()],
        hidden: vec!["H1".into(), "H13".into()],
    };
    let (shown, badge) = with_population(&stored, &st, &prefs);
    let ids: Vec<&str> = shown.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, ["H10", "H8", "H2", "H3", "H4"]);
    assert_eq!(shown[0].text, "Your 2nd longest session of 2026.");
    assert!(badge.is_none());
    // The only sitting of its year is not its "longest".
    let lonely = Standing { sessions_in_year: Some(1), ..st };
    let (shown, _) = with_population(&stored, &lonely, &prefs);
    assert!(shown.iter().all(|h| h.id != "H10"));
}

#[test]
fn the_baseline_window_forgets_what_fell_out() {
    let hist = history();
    let pos = Positions::default();
    let mut b = Baseline::new(chrono_tz::Tz::UTC, 1, true);
    b.advance(&hist, &[], &pos, hist[399].ts + 1);
    let w = b.win[&Feature::Language].total;
    let a = b.all[&Feature::Language].total;
    assert_eq!(a, 400.0);
    // one day at one listen every ten minutes
    assert!((w - 144.0).abs() <= 1.0, "{w}");
}

/// #164: the Shared Spool stretch of a sitting is a chapter, with who was
/// there, its share, and the solo stretch beside it; never whose picks.
#[test]
fn a_spool_stretch_is_a_chapter_of_the_sitting() {
    let (mut ls, skips) = golden();
    for x in ls.iter_mut().skip(30) {
        x.joint = true;
        x.spool = Some("sp-1".into());
        x.company = Some("Colin, Priya".into());
    }
    let c = run(&ls, &skips, &history());
    let sp = c.stats.spool.as_ref().expect("a chapter");
    assert_eq!(sp.uuid, "sp-1");
    assert_eq!(sp.listens, 30);
    assert!((sp.share - 0.5).abs() < 1e-9);
    assert_eq!(sp.company, ["Colin", "Priya"]);
    assert_eq!(sp.started_at, ls[30].ts);
    assert_eq!(sp.together.listens + sp.solo.as_ref().unwrap().listens, 60);
    let h = c.stats.headlines.iter().find(|h| h.id == "H14").expect("a headline");
    assert_eq!(h.text, "A Shared Spool with Colin and Priya: 50% of the sitting.");

    // A sitting with no joint listen has no chapter and no headline.
    let (ls, skips) = golden();
    let c = run(&ls, &skips, &history());
    assert!(c.stats.spool.is_none());
    assert!(!c.stats.headlines.iter().any(|h| h.id == "H14"));
}

#[test]
fn names_read_as_a_list() {
    let n = |v: &[&str]| names_list(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(n(&["Colin"]), "Colin");
    assert_eq!(n(&["Colin", "Priya"]), "Colin and Priya");
    assert_eq!(n(&["Colin", "Priya", "Sam"]), "Colin, Priya and Sam");
}
