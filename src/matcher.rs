//! One matcher for every "is this the same track?" question: MusicBrainz
//! lookups, lyrics, "Look again" on the sanitiser, and finding a listen's
//! item on Plex, Navidrome, Jellyfin and Emby.
//!
//! Lookups used to ask once, with the names exactly as a client sent them,
//! and take the first answer. Most misses were not missing music but
//! decoration: "I (Original Motion Picture Soundtrack)", "Planet Pit (Deluxe
//! Version)", "- Remastered 2011", "feat. X", or "A.R. Rahman" spelled
//! "A. R. Rahman". So a lookup now walks [`plan`]'s tiers, each looser than the
//! last, and every candidate any tier returns is [`score`]d against what the
//! listen actually says. A candidate at or above [`ACCEPT`] is used; one below
//! it is a guess, and a guess goes to a person for review — never into the
//! listen on its own. Only the search as sent can be used unasked: anything
//! the looser tiers find, and any candidate that matches only once an
//! edition tail is removed, waits for a person (#163).
//!
//! Pure: no I/O, so each caller keeps its own client, rate limit and cache.

use std::sync::OnceLock;

use regex::Regex;

/// A candidate scoring at least this is used without asking.
pub const ACCEPT: f64 = 0.82;
/// Below this a candidate is not worth showing anyone.
pub const SHOW: f64 = 0.45;

/// How far a candidate's length may be from the listen's and still count as
/// the same recording, in seconds.
pub const DURATION_SLACK_SECS: i64 = 3;

/// The key two spellings of one name share: decomposed and stripped of
/// accents, lower case, letters and digits only, `&` read as "and". "A.R.
/// Rahman", "A. R. Rahman" and "AR Rahman" all give `arrahman`; "Beyoncé"
/// and "Beyonce" give `beyonce`. Scripts without case (Hangul, Tamil, CJK)
/// pass through as they are.
pub fn key(s: &str) -> String {
    crate::db::normalise_artist(&s.replace('&', " and "))
}

/// The same folding, keeping word boundaries: for token comparisons.
pub fn words(s: &str) -> Vec<String> {
    s.replace('&', " and ")
        .split(|c: char| !c.is_alphanumeric())
        .map(crate::db::normalise_artist)
        .filter(|w| !w.is_empty())
        .collect()
}

fn decoration_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // A bracketed or dashed tail that says which *edition* this is,
        // never what the music is. Words, not shapes: "(Part 2)" and
        // "- Interlude" are titles, not decoration.
        let words = r"original(?:\s+(?:motion\s+picture|television|series|film|game|video\s+game|broadway|cast))?(?:\s+(?:soundtrack|score|cast\s+recording|recording))|soundtrack|ost|deluxe(?:\s+(?:version|edition))?|expanded(?:\s+edition)?|special\s+edition|anniversary(?:\s+edition)?|\d+(?:st|nd|rd|th)\s+anniversary(?:\s+edition)?|remaster(?:ed)?(?:\s+\d{4})?|\d{4}\s+remaster(?:ed)?|bonus\s+track(?:\s+version)?|explicit|clean|radio\s+edit|single\s+version|album\s+version|mono|stereo|live(?:\s+(?:at|from|in)\s+[^)\]]+)?|from\s+[^)\]]*(?:soundtrack|motion\s+picture|series|film)[^)\]]*|from\s+[\x22“”„'‘’][^)\]]+[\x22“”'‘’]";
        Regex::new(&format!(
            r"(?ix)
            \s*(?:
                [(\[]\s*(?:{words})\s*[)\]]        # (Deluxe Version), [Live]
              | \s-\s+(?:{words})\s*$             # - Remastered 2011
            )"
        ))
        .expect("decoration regex")
    })
}

/// An unquoted `(From X)` / `[From X]` tail, with X captured. Not decoration
/// by itself ("(From the Inside)" is a title), only when X is the release it
/// sits on: see [`strip_from_release`].
fn from_tail_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s*[(\[]\s*from\s+([^)\]]+?)\s*[)\]]\s*$").expect("from-tail regex")
    })
}

/// `title` without a trailing `(From X)` when X names the release
/// (`"Theme (From Avengers: Doomsday)"` on *Avengers: Doomsday (Original
/// Motion Picture Soundtrack)*), #174. `None` when there is no such tail or X
/// isn't in the release title, so "(From the Inside)" stays a title.
pub fn strip_from_release(title: &str, release_title: &str) -> Option<String> {
    let caps = from_tail_re().captures(title)?;
    let what = key(caps.get(1)?.as_str());
    if what.is_empty() || !key(release_title).contains(&what) {
        return None;
    }
    let core = title[..caps.get(0)?.start()].trim();
    (!core.is_empty()).then(|| core.to_string())
}

fn featuring_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s*[(\[]?\s*\b(?:feat\.?|ft\.?|featuring|with)\s+[^)\]]+[)\]]?\s*$")
            .expect("featuring regex")
    })
}

/// A title or album name without its edition decoration, and what was
/// removed (kept as hints: "Live" still tells a live recording from a studio
/// one when scoring). Repeated until nothing more comes off, so "X (Deluxe
/// Version) [Remastered]" loses both. Never strips a name to nothing.
pub fn strip_decorations(s: &str) -> (String, Vec<String>) {
    let mut core = s.trim().to_string();
    let mut hints = Vec::new();
    loop {
        let before = core.clone();
        if let Some(m) = decoration_re().find(&core) {
            let cut = core[m.start()..m.end()].to_string();
            let next = format!("{}{}", &core[..m.start()], &core[m.end()..]).trim().to_string();
            if next.is_empty() {
                break;
            }
            hints.push(cut.trim().trim_matches(['(', ')', '[', ']', '-', ' ']).to_string());
            core = next;
        }
        if let Some(m) = featuring_re().find(&core) {
            let next = core[..m.start()].trim().to_string();
            if !next.is_empty() {
                hints.push(core[m.start()..].trim().to_string());
                core = next;
            }
        }
        if core == before {
            break;
        }
    }
    (core, hints)
}

/// Every artist a credit string names, primary first. Splits on the joiners
/// clients use ("feat.", "ft.", "featuring", "&", ",", ";", " x ", " / "),
/// so it over-splits real names that contain them ("Simon & Garfunkel"):
/// use the whole string first and these only as a looser tier.
pub fn credited(artist: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)\s*(?:\bfeat\.?|\bft\.?|\bfeaturing\b|\bwith\b|&|,|;|\s/\s|\sx\s|\svs\.?\s)\s*",
        )
        .expect("credit regex")
    });
    let mut out: Vec<String> = Vec::new();
    for part in re.split(artist) {
        let p = part.trim();
        if !p.is_empty() && !out.iter().any(|o| key(o) == key(p)) {
            out.push(p.to_string());
        }
    }
    out
}

/// What a listen says about itself, as the matcher reads it.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<i64>,
}

/// One search to make: names to put in a query, loosest last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// 0 = as sent; higher = looser. Kept with each candidate it produced.
    pub tier: u8,
}

/// The searches to make for a listen, tightest first, no two alike:
///
/// 0. as sent;
/// 1. title and album without decoration;
/// 2. the primary artist alone (a "feat." or "&" credit);
/// 3. each other credited artist — a track credited only to Bob on Alice's
///    release is found under Bob;
/// 4. title and album only, no artist (scored hard on the artist afterwards).
pub fn plan(w: &Wanted) -> Vec<Query> {
    let mut out: Vec<Query> = Vec::new();
    let mut push = |q: Query| {
        let same = |a: &Query| {
            key(&a.title) == key(&q.title)
                && a.artist.as_deref().map(key) == q.artist.as_deref().map(key)
                && a.album.as_deref().map(key) == q.album.as_deref().map(key)
        };
        if !q.title.trim().is_empty() && !out.iter().any(same) {
            out.push(q);
        }
    };
    let artist = w.artist.trim();
    let (title, _) = strip_decorations(&w.title);
    let album = w.album.as_deref().map(|a| strip_decorations(a).0);
    push(Query {
        title: w.title.trim().into(),
        artist: Some(artist.into()),
        album: w.album.clone(),
        tier: 0,
    });
    push(Query {
        title: title.clone(),
        artist: Some(artist.into()),
        album: album.clone(),
        tier: 1,
    });
    let names = credited(artist);
    if let Some(primary) = names.first() {
        push(Query {
            title: title.clone(),
            artist: Some(primary.clone()),
            album: album.clone(),
            tier: 2,
        });
    }
    for other in names.iter().skip(1) {
        push(Query {
            title: title.clone(),
            artist: Some(other.clone()),
            album: album.clone(),
            tier: 3,
        });
    }
    push(Query { title, artist: None, album, tier: 4 });
    out
}

/// Escape a value for a Lucene query (MusicBrainz's search): a quote or a
/// colon in a title otherwise breaks the query or changes its meaning.
pub fn lucene(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "+-&|!(){}[]^\"~*?:\\/".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// What a source answered with.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub title: String,
    /// Every credited artist's name.
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_secs: Option<i64>,
}

/// How alike two names are, 0–1: 1 when their keys are equal (or one side
/// only lacks decoration), else the overlap of their words (Dice).
pub fn name_similarity(a: &str, b: &str) -> f64 {
    let (ka, kb) = (key(a), key(b));
    if ka.is_empty() || kb.is_empty() {
        return 0.0;
    }
    if ka == kb {
        return 1.0;
    }
    let (sa, sb) = (strip_decorations(a).0, strip_decorations(b).0);
    if key(&sa) == key(&sb) {
        return 0.97;
    }
    let (wa, wb) = (words(&sa), words(&sb));
    if wa.is_empty() || wb.is_empty() {
        return 0.0;
    }
    let common = wa.iter().filter(|w| wb.contains(w)).count() as f64;
    2.0 * common / (wa.len() + wb.len()) as f64
}

/// How well a candidate fits a listen, 0–1, with the reasons. Title and
/// artist carry it; the album and the length move it. A different artist is
/// fatal whatever else agrees — the same title by someone else is a cover,
/// not this recording.
pub fn score(w: &Wanted, c: &Candidate) -> (f64, Vec<String>) {
    score_as(w, c, true)
}

/// [`score`] for lyrics: the words of a remaster or a deluxe edition's track
/// are the words of the track, and showing them files nothing on the listen
/// (*Other versions* swaps them), so an edition tail does not hold a lyric
/// back. IDs are what the edition rule protects.
pub fn score_words(w: &Wanted, c: &Candidate) -> (f64, Vec<String>) {
    score_as(w, c, false)
}

fn score_as(w: &Wanted, c: &Candidate, editions_matter: bool) -> (f64, Vec<String>) {
    let mut why = Vec::new();
    let title = name_similarity(&w.title, &c.title);
    let sent = credited(&w.artist);
    let artist = c
        .artists
        .iter()
        .map(|a| {
            let whole = name_similarity(&w.artist, a);
            sent.iter().map(|s| name_similarity(s, a)).fold(whole, f64::max)
        })
        .fold(0.0, f64::max);
    if artist < 0.5 {
        why.push(format!("artist differs ({})", c.artists.join(", ")));
        return (artist * 0.3, why);
    }
    let mut s = 0.55 * title + 0.35 * artist;
    match (&w.album, &c.album) {
        (Some(a), Some(b)) => {
            let al = name_similarity(a, b);
            s += 0.10 * al;
            if al < 0.5 {
                why.push(format!("on another release ({b})"));
            }
        }
        _ => s += 0.05,
    }
    if let (Some(a), Some(b)) = (w.duration_secs, c.duration_secs) {
        let off = (a - b).abs();
        if off <= DURATION_SLACK_SECS {
            s += 0.05;
            why.push("same length".into());
        } else if off > 30 {
            s -= 0.15;
            why.push(format!("length differs by {off}s"));
        }
    }
    if title < 0.8 {
        why.push(format!("title differs ({})", c.title));
    }
    // Names alike only once an edition tail comes off are another edition,
    // not this one: "Live", "Deluxe", "(Original Motion Picture
    // Soundtrack)", a remaster from another country. Never used unasked —
    // a person picks (#163, 2026-12-16).
    let edition = |a: &str, b: &str| key(a) != key(b) && name_similarity(a, b) >= 0.97;
    let album_edition = matches!((&w.album, &c.album), (Some(a), Some(b)) if edition(a, b));
    if editions_matter && (edition(&w.title, &c.title) || album_edition) {
        why.push("another edition".into());
        s = s.min(ACCEPT - 0.01);
    }
    (s.clamp(0.0, 1.0), why)
}

/// The verdict on a set of scored candidates.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict<T> {
    /// Confident: use it.
    Accept(T, f64),
    /// Plausible but unsure: ask a person, best first.
    Review(Vec<(T, f64)>),
    /// Nothing worth showing.
    Miss,
}

/// Decide over scored candidates. A best candidate at or above [`ACCEPT`]
/// is accepted only when nothing else is within 0.03 of it — two near-equal
/// answers are a question, not an answer.
pub fn decide<T: Clone>(mut scored: Vec<(T, f64)>) -> Verdict<T> {
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.retain(|(_, s)| *s >= SHOW);
    match scored.as_slice() {
        [] => Verdict::Miss,
        [(best, s), rest @ ..]
            if *s >= ACCEPT && rest.first().is_none_or(|(_, r)| s - r > 0.03) =>
        {
            Verdict::Accept(best.clone(), *s)
        }
        _ => {
            scored.truncate(8);
            Verdict::Review(scored)
        }
    }
}

/// The MBID in whatever a person pasted: a bare UUID, or a MusicBrainz link
/// of the expected kind (`release`, `recording`, `release-group`, `artist`,
/// `work`), with or without a query string, fragment or trailing slash.
/// `Err` says why it was refused — a link of another kind is refused rather
/// than its UUID taken, since a recording's id in a release field files
/// nothing and says nothing.
pub fn mbid_from_input(input: &str, kind: &str) -> Result<String, String> {
    static UUID: OnceLock<Regex> = OnceLock::new();
    static LINK: OnceLock<Regex> = OnceLock::new();
    let uuid = UUID.get_or_init(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
    });
    let link = LINK.get_or_init(|| {
        Regex::new(r"(?i)^(?:https?://)?(?:[a-z]+\.)?musicbrainz\.org/(release-group|release|recording|artist|work|track)/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:[/?#].*)?$").unwrap()
    });
    let s = input.trim();
    if uuid.is_match(s) {
        return Ok(s.to_ascii_lowercase());
    }
    if let Some(c) = link.captures(s) {
        let got = c[1].to_ascii_lowercase();
        if got == kind {
            return Ok(c[2].to_ascii_lowercase());
        }
        return Err(format!("that is a MusicBrainz {got} link; this field takes a {kind}"));
    }
    Err(format!("not a MusicBrainz {kind} ID or link"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_of_one_name_share_a_key() {
        assert_eq!(key("A.R. Rahman"), key("A. R. Rahman"));
        assert_eq!(key("AR Rahman"), key("A. R. Rahman"));
        assert_eq!(key("Beyoncé"), key("Beyonce"));
        assert_eq!(key("Simon & Garfunkel"), key("Simon and Garfunkel"));
        // Hangul decomposes to jamo under NFKD; what matters is that a
        // precomposed and a decomposed spelling meet, and nothing is lost.
        let nfd: String = unicode_normalization::UnicodeNormalization::nfd("이문세").collect();
        assert_eq!(key("이문세"), key(&nfd));
        assert!(!key("이문세").is_empty());
        assert_ne!(
            key("이문세"),
            key("Lee Moon Sae"),
            "a transliteration is an alias, not a spelling"
        );
    }

    /// The albums on the "Not on MusicBrainz" list that motivated this.
    #[test]
    fn edition_decoration_comes_off_and_the_title_stays() {
        let cases = [
            ("I (Original Motion Picture Soundtrack)", "I"),
            (
                "Chilling Adventures of Sabrina: Pt. 4 (Original Television Soundtrack)",
                "Chilling Adventures of Sabrina: Pt. 4",
            ),
            ("Clair Obscur: Expedition 33 (Original Soundtrack)", "Clair Obscur: Expedition 33"),
            ("Planet Pit (Deluxe Version)", "Planet Pit"),
            (
                "Tower of God: Workshop Battle (Original Series Soundtrack)",
                "Tower of God: Workshop Battle",
            ),
            ("Here Comes the Sun - Remastered 2009", "Here Comes the Sun"),
            ("Hotel California - 2013 Remaster", "Hotel California"),
            ("Song (Deluxe Edition) [Remastered]", "Song"),
            ("Get Lucky (feat. Pharrell Williams)", "Get Lucky"),
            ("Get Lucky feat. Pharrell Williams", "Get Lucky"),
            (
                "Frieren: Beyond Journey's End (Original Soundtrack)",
                "Frieren: Beyond Journey's End",
            ),
        ];
        for (sent, core) in cases {
            assert_eq!(strip_decorations(sent).0, core, "{sent}");
        }
    }

    #[test]
    fn a_title_that_is_only_a_title_is_left_alone() {
        for t in [
            "Interlude (Part 2)",
            "Live and Let Die",
            "Soundtrack to My Life",
            "(Untitled)",
            "Remaster",
            "OST",
        ] {
            assert_eq!(strip_decorations(t).0, t, "{t}");
        }
    }

    #[test]
    fn a_credit_is_split_into_its_artists_primary_first() {
        assert_eq!(credited("Ilse Varga feat. Tomas Brandt"), vec!["Ilse Varga", "Tomas Brandt"]);
        assert_eq!(
            credited("Daft Punk, Pharrell Williams & Nile Rodgers"),
            vec!["Daft Punk", "Pharrell Williams", "Nile Rodgers"]
        );
        assert_eq!(credited("Lab Philharmonic; Anna Lind"), vec!["Lab Philharmonic", "Anna Lind"]);
        assert_eq!(
            credited("Moss & Fern"),
            vec!["Moss", "Fern"],
            "over-splits: the plan tries the whole name first"
        );
    }

    #[test]
    fn the_plan_goes_from_as_sent_to_loosest_without_repeats() {
        let w = Wanted {
            title: "The End of the World (Deluxe Version)".into(),
            artist: "Alice feat. Bob".into(),
            album: Some("Album (Deluxe Version)".into()),
            duration_secs: None,
        };
        let p = plan(&w);
        assert_eq!(p[0].artist.as_deref(), Some("Alice feat. Bob"));
        assert_eq!(p[1].title, "The End of the World");
        assert!(p.iter().any(|q| q.artist.as_deref() == Some("Alice") && q.tier == 2));
        assert!(
            p.iter().any(|q| q.artist.as_deref() == Some("Bob") && q.tier == 3),
            "the track artist alone"
        );
        assert!(p.last().unwrap().artist.is_none());
        let plain = plan(&Wanted {
            title: "Xtal".into(),
            artist: "Aphex Twin".into(),
            ..Default::default()
        });
        assert_eq!(plain.len(), 2, "nothing to strip or split: as sent, then title alone");
    }

    #[test]
    fn lucene_specials_are_escaped() {
        assert_eq!(lucene(r#"Say "Hi": (Live)"#), r#"Say \"Hi\"\: \(Live\)"#);
        assert_eq!(lucene("AC/DC"), r"AC\/DC");
    }

    #[test]
    fn the_same_recording_scores_high_and_a_cover_does_not() {
        let w = Wanted {
            title: "Paranoid Android".into(),
            artist: "Radiohead".into(),
            album: Some("OK Computer".into()),
            duration_secs: Some(387),
        };
        let same = Candidate {
            title: "Paranoid Android".into(),
            artists: vec!["Radiohead".into()],
            album: Some("OK Computer".into()),
            duration_secs: Some(386),
        };
        let cover = Candidate { artists: vec!["Brad Mehldau".into()], ..same.clone() };
        let bootleg = Candidate {
            album: Some("Live at the Astoria".into()),
            duration_secs: Some(452),
            ..same.clone()
        };
        let (s, _) = score(&w, &same);
        assert!(s >= ACCEPT, "{s}");
        assert!(score(&w, &cover).0 < SHOW, "a cover is another artist");
        let (b, why) = score(&w, &bootleg);
        assert!(b < s && b < ACCEPT, "{b} {why:?}");
    }

    #[test]
    fn a_spelling_variant_matches_and_a_decorated_title_is_a_question() {
        let w =
            Wanted { title: "Jai Ho".into(), artist: "A.R. Rahman".into(), ..Default::default() };
        let spelled = Candidate {
            title: "Jai Ho".into(),
            artists: vec!["A. R. Rahman".into()],
            ..Default::default()
        };
        assert!(score(&w, &spelled).0 >= ACCEPT, "{:?}", score(&w, &spelled));
        // Found, and shown to a person — never used unasked (#163).
        let decorated = Candidate {
            title: "Jai Ho (From \"Slumdog Millionaire\" Soundtrack)".into(),
            ..spelled.clone()
        };
        let (s, why) = score(&w, &decorated);
        assert!((SHOW..ACCEPT).contains(&s), "{s} {why:?}");
        assert!(why.iter().any(|y| y == "another edition"));
        let feat = Wanted {
            title: "Get Lucky".into(),
            artist: "Daft Punk feat. Pharrell Williams".into(),
            ..Default::default()
        };
        let c = Candidate {
            title: "Get Lucky".into(),
            artists: vec!["Daft Punk".into(), "Pharrell Williams".into()],
            ..Default::default()
        };
        assert!(score(&feat, &c).0 >= ACCEPT);
    }

    /// The four cases from #163's 2026-12-16 comment: an edition's tail is
    /// never stripped into an automatic match.
    #[test]
    fn another_edition_is_never_used_unasked() {
        let cases = [
            // 1. a deluxe edition, with tracks the original lacks
            ("Planet Pit", "Planet Pit (Deluxe Version)", "Pitbull"),
            // 2. a soundtrack and the studio album of one name
            ("Frozen", "Frozen (Original Motion Picture Soundtrack)", "Various"),
            // 3. a live album and the studio one
            ("Unplugged", "Unplugged (Live)", "Alice"),
            // 4. a remaster
            ("Abbey Road", "Abbey Road (Remastered 2019)", "The Beatles"),
        ];
        for (sent, other, artist) in cases {
            for (a, b) in [(sent, other), (other, sent)] {
                let w = Wanted {
                    title: "Track".into(),
                    artist: artist.into(),
                    album: Some(a.into()),
                    duration_secs: Some(200),
                };
                let c = Candidate {
                    title: "Track".into(),
                    artists: vec![artist.into()],
                    album: Some(b.into()),
                    duration_secs: Some(200),
                };
                let (s, why) = score(&w, &c);
                assert!(s < ACCEPT, "{a} → {b}: {s} {why:?}");
                assert!(s >= SHOW, "still shown for review: {a} → {b}: {s}");
            }
        }
        // The live recording of a title, against the studio one.
        let w = Wanted {
            title: "Hallelujah (Live)".into(),
            artist: "Jeff Buckley".into(),
            ..Default::default()
        };
        let c = Candidate {
            title: "Hallelujah".into(),
            artists: vec!["Jeff Buckley".into()],
            ..Default::default()
        };
        assert!(score(&w, &c).0 < ACCEPT);
    }

    #[test]
    fn two_near_equal_answers_are_a_question() {
        assert_eq!(decide(vec![("a", 0.95), ("b", 0.5)]), Verdict::Accept("a", 0.95));
        assert!(
            matches!(decide(vec![("a", 0.95), ("b", 0.94)]), Verdict::Review(v) if v.len() == 2)
        );
        assert!(matches!(decide(vec![("a", 0.6)]), Verdict::Review(_)));
        assert_eq!(decide(vec![("a", 0.2)]), Verdict::<&str>::Miss);
        assert_eq!(decide(Vec::<(&str, f64)>::new()), Verdict::Miss);
    }

    #[test]
    fn a_pasted_id_or_link_gives_its_mbid() {
        let id = "79457e73-1ea6-4dc4-bdf5-3a0f2bcd6f1e";
        assert_eq!(mbid_from_input(id, "release").unwrap(), id);
        assert_eq!(mbid_from_input(&format!("  {}  ", id.to_uppercase()), "release").unwrap(), id);
        for link in [
            format!("https://musicbrainz.org/release/{id}"),
            format!("https://musicbrainz.org/release/{id}/"),
            format!("musicbrainz.org/release/{id}?tab=details#x"),
            format!("https://beta.musicbrainz.org/release/{id}/cover-art"),
        ] {
            assert_eq!(mbid_from_input(&link, "release").unwrap(), id, "{link}");
        }
        let e = mbid_from_input(&format!("https://musicbrainz.org/recording/{id}"), "release")
            .unwrap_err();
        assert!(e.contains("recording link"), "{e}");
        assert!(mbid_from_input("https://example.com/release/x", "release").is_err());
        assert!(mbid_from_input(&format!("https://musicbrainz.org/release-group/{id}"), "release")
            .is_err());
        assert_eq!(
            mbid_from_input(
                &format!("https://musicbrainz.org/release-group/{id}"),
                "release-group"
            )
            .unwrap(),
            id
        );
    }
}
