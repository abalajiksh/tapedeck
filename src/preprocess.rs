//! What happens to a listen between arriving and being recorded (#207): each
//! person's own edits to its title, artists and album, then the split of a
//! joined artist credit, then whether it waits for a look before it is
//! forwarded.
//!
//! Each is a [`Stage`] over a [`Draft`], and [`Rules::compile`] is the only
//! place that lists them. A stage from somewhere else (a script) needs to
//! implement the trait and be put in that list, in place of these or beside
//! them; nothing that records a listen knows which stages ran.
//!
//! Held to, whatever the rules say:
//!
//! * a rule never costs a listen: a title or artist it would empty is kept;
//! * a rule never doubles one: what was sent is stored ([`Prepared::sent`])
//!   and the duplicate check reads both;
//! * what a rule changed is what gets forwarded, but a split never is:
//!   Last.fm gets the credit joined, as it was named.

use crate::db::{normalise_credit_by, split_credit};
use crate::models::Play;
use regex::{Captures, Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Limits on one person's rules: every listen they send is run through all of
/// them.
const MOST_RULES: usize = 200;
const LONGEST_TEXT: usize = 500;
/// A day, in seconds.
const LONGEST_HEARD: u32 = 86_400;
/// Compiled size of one expression, which bounds `\w{1000}{1000}`.
const LARGEST_REGEX: usize = 1 << 20;

// ── What a person writes ──

/// Your preprocessing rules, applied in this order to every listen before it
/// is recorded.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default, deny_unknown_fields)]
#[schema(as = PreprocessingRules)]
pub struct Document {
    /// Changes to the title, artists or album.
    pub edits: Vec<Edit>,
    /// How a joined artist string is split into the people it credits.
    pub artists: Artists,
    /// Listens to look at before they are forwarded.
    pub review: Vec<Review>,
}

/// How artists are found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default, deny_unknown_fields)]
#[schema(as = PreprocessingArtists)]
pub struct Artists {
    /// Used instead of the built-in delimiters. Empty keeps the built-in ones.
    pub delimiters: Vec<String>,
    /// Used as well. A delimiter made of letters (`x`, `and`) only counts as a
    /// word of its own; any other is found anywhere, as typed.
    pub delimiters_extra: Vec<String>,
    /// Names never cut, wherever they appear in the string: plain text in any
    /// case, or `/a regular expression/`.
    pub ignore: Vec<String>,
    /// Split the artist string. When false it is kept whole.
    pub from_artist: bool,
    /// Also credit the guests a title names: "(feat. …)", "ft. …". The title
    /// itself is left as it is.
    pub from_title: bool,
    /// Split even when the source sent a proper list of artists.
    pub split_lists: bool,
}

impl Default for Artists {
    fn default() -> Self {
        Self {
            delimiters: Vec::new(),
            delimiters_extra: Vec::new(),
            ignore: Vec::new(),
            from_artist: true,
            from_title: false,
            split_lists: false,
        }
    }
}

/// What an edit changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(as = PreprocessingField)]
pub enum Field {
    Title,
    /// Every artist name on the listen, the album artist's included.
    Artist,
    Album,
}

/// Find and replace in one field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = PreprocessingEdit)]
pub struct Edit {
    pub field: Field,
    /// Plain text, matched exactly, or `/a regular expression/` with the flags
    /// `i`, `m`, `s` and `x`. Every match is replaced.
    #[schema(example = "/ - Remastered( \\d{4})?$/i", min_length = 1, max_length = 500)]
    pub search: String,
    /// What to put there; empty removes the match. `$1` and `$<name>` are the
    /// expression's groups. An album left empty is removed; a title or an
    /// artist never is.
    #[serde(default)]
    #[schema(max_length = 500)]
    pub replace: String,
    /// Only for listens where all of these hold, read from the listen as it
    /// was sent. Empty is every listen.
    #[serde(default)]
    pub when: Vec<Condition>,
}

/// What a condition reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(as = PreprocessingConditionField)]
pub enum About {
    Title,
    Artist,
    Album,
    /// The player the client named.
    Player,
    /// The streaming service the client named.
    Service,
    /// Where it reached Tapedeck from: the source (`plex`, `listenbrainz`) or
    /// the app that sent it.
    Source,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = PreprocessingCondition)]
pub struct Condition {
    pub field: About,
    /// Plain text the field contains, or `/a regular expression/`.
    #[schema(min_length = 1, max_length = 500)]
    pub matches: String,
}

/// Listens to hold for a look. They are recorded and counted at once, and
/// forwarded only when you say so.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = PreprocessingReview)]
pub struct Review {
    /// Shown beside what it held.
    #[serde(default)]
    #[schema(max_length = 100)]
    pub name: String,
    /// All of these hold, read from the listen as it would be recorded.
    #[serde(default)]
    pub when: Vec<Condition>,
    /// And it was heard for less than this many seconds, at most a day. A
    /// listen whose source never said how long matches no such rule.
    #[serde(default)]
    #[schema(maximum = 86400)]
    pub heard_under: Option<u32>,
}

// ── Patterns ──

/// `/…/flags` as an expression, anything else as itself.
fn as_regex(s: &str) -> Option<(&str, &str)> {
    let (body, flags) = s.strip_prefix('/')?.rsplit_once('/')?;
    (!body.is_empty() && flags.chars().all(|c| c.is_ascii_alphabetic())).then_some((body, flags))
}

fn compile(text: &str, what: &str, any_case: bool) -> Result<Regex, String> {
    if text.chars().count() > LONGEST_TEXT {
        return Err(format!("{what} is longer than {LONGEST_TEXT} characters"));
    }
    let (body, flags) = match as_regex(text) {
        Some((b, f)) => (b.to_string(), f),
        None if text.is_empty() => return Err(format!("{what} is empty")),
        None => (regex::escape(text), if any_case { "i" } else { "" }),
    };
    let mut b = RegexBuilder::new(&body);
    b.size_limit(LARGEST_REGEX);
    for f in flags.chars() {
        match f {
            'i' => b.case_insensitive(true),
            'm' => b.multi_line(true),
            's' => b.dot_matches_new_line(true),
            'x' => b.ignore_whitespace(true),
            // What JavaScript's mean is what happens anyway.
            'g' | 'u' => &mut b,
            _ => return Err(format!("{what}: {text} has the flag {f}, which means nothing here")),
        };
    }
    b.build().map_err(|e| match e {
        regex::Error::CompiledTooBig(_) => format!("{what}: {text} is too large an expression"),
        // Its last line says what; the ones before draw where.
        e => {
            let e = e.to_string();
            format!("{what}: {text}: {}", e.lines().last().unwrap_or_default().trim())
        }
    })
}

/// JavaScript's replacement syntax, as the issue's examples write it, in this
/// crate's: `$1` → `${1}`, `$<name>` → `${name}`, `$&` → `${0}`, and a `$` that
/// is none of them is a dollar.
fn replacement(s: &str) -> String {
    static GROUP: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\$(?:(\d{1,2})|<(\w+)>|(&)|(\$))?").unwrap());
    GROUP
        .replace_all(s, |c: &Captures| match (c.get(1).or(c.get(2)), c.get(3)) {
            (Some(g), _) => format!("${{{}}}", g.as_str()),
            (None, Some(_)) => "${0}".into(),
            _ => "$$".into(),
        })
        .into_owned()
}

// ── Compiled ──

struct Swap {
    field: Field,
    find: Regex,
    put: String,
    when: Vec<(About, Regex)>,
}

impl Swap {
    /// The value with every match replaced, or `None` when nothing matched.
    fn on(&self, value: &str) -> Option<String> {
        if !self.find.is_match(value) {
            return None;
        }
        // Taking a word out leaves the spaces from either side of it.
        let out = self.find.replace_all(value, self.put.as_str());
        Some(out.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

struct Edits(Vec<Swap>);

struct Credits {
    /// `None` is the built-in delimiters.
    cut: Option<Regex>,
    keep: Vec<Regex>,
    from_artist: bool,
    from_title: bool,
    split_lists: bool,
}

struct Held {
    name: String,
    when: Vec<(About, Regex)>,
    heard_under: Option<u32>,
}
struct Reviews(Vec<Held>);

/// One person's rules, compiled.
#[derive(Default)]
pub struct Rules {
    stages: Vec<Box<dyn Stage>>,
}

fn conditions(list: &[Condition], what: &str) -> Result<Vec<(About, Regex)>, String> {
    list.iter()
        .map(|c| Ok((c.field, compile(&c.matches, &format!("{what}, its condition"), false)?)))
        .collect()
}

impl Rules {
    /// Refuses, in words, anything that could not run.
    pub fn compile(doc: &Document) -> Result<Self, String> {
        let a = &doc.artists;
        let count = doc.edits.len()
            + doc.review.len()
            + a.delimiters.len()
            + a.delimiters_extra.len()
            + a.ignore.len();
        if count > MOST_RULES {
            return Err(format!("at most {MOST_RULES} rules in all, and these are {count}"));
        }
        let swaps = doc.edits.iter().enumerate().map(|(i, e)| {
            let what = format!("edit {}", i + 1);
            if e.replace.chars().count() > LONGEST_TEXT {
                return Err(format!(
                    "{what}: its replacement is longer than {LONGEST_TEXT} characters"
                ));
            }
            let regex = as_regex(&e.search).is_some();
            Ok(Swap {
                field: e.field,
                find: compile(&e.search, &what, false)?,
                put: if regex { replacement(&e.replace) } else { e.replace.replace('$', "$$") },
                when: conditions(&e.when, &what)?,
            })
        });
        let edits = Edits(swaps.collect::<Result<_, String>>()?);
        let keep = a.ignore.iter().map(|n| compile(n, "a name never cut", true));
        let credits = Credits {
            cut: delimiters(a)?,
            keep: keep.collect::<Result<_, _>>()?,
            from_artist: a.from_artist,
            from_title: a.from_title,
            split_lists: a.split_lists,
        };
        let held = doc.review.iter().enumerate().map(|(i, r)| {
            let what = format!("review rule {}", i + 1);
            if r.when.is_empty() && r.heard_under.is_none() {
                return Err(format!("{what} has no condition, so it would hold every listen"));
            }
            if r.name.chars().count() > 100 {
                return Err(format!("{what}: its name is longer than 100 characters"));
            }
            if r.heard_under.is_some_and(|s| s > LONGEST_HEARD) {
                return Err(format!(
                    "{what}: heard for less than is at most {LONGEST_HEARD} seconds"
                ));
            }
            Ok(Held {
                name: r.name.trim().to_string(),
                when: conditions(&r.when, &what)?,
                heard_under: r.heard_under,
            })
        });
        let reviews = Reviews(held.collect::<Result<_, String>>()?);
        Ok(Self { stages: vec![Box::new(edits), Box::new(credits), Box::new(reviews)] })
    }

    /// What a listen becomes. `client` is the app that sent it.
    pub fn prepare(&self, sent: &Play, client: Option<&str>) -> Prepared {
        let mut d = Draft {
            play: sent.clone(),
            sent,
            client: client.unwrap_or_default(),
            joined: None,
            review: None,
        };
        if self.stages.is_empty() {
            d.joined = crate::db::normalise_credit(&mut d.play);
        }
        for s in &self.stages {
            s.run(&mut d);
        }
        let whole = d.joined.as_deref().unwrap_or(&d.play.artist);
        let was = |changed: bool, v: &str| changed.then(|| v.to_string());
        Prepared {
            sent: Sent {
                title: was(d.play.title != sent.title, &sent.title),
                artist: was(whole.trim() != sent.artist.trim(), &sent.artist),
                album: sent.album.clone().filter(|a| d.play.album.as_ref() != Some(a)),
            },
            play: d.play,
            joined: d.joined,
            review: d.review,
        }
    }
}

fn delimiters(a: &Artists) -> Result<Option<Regex>, String> {
    if a.delimiters.is_empty() && a.delimiters_extra.is_empty() {
        return Ok(None);
    }
    let own = a.delimiters.iter().chain(&a.delimiters_extra).map(String::as_str);
    let builtin = crate::db::CREDIT_SEPARATORS.iter().copied().filter(|_| a.delimiters.is_empty());
    let mut any = Vec::new();
    for d in own {
        let word = d.trim();
        if word.is_empty() || word.chars().count() > 20 {
            return Err("a delimiter is between 1 and 20 characters, and not only spaces".into());
        }
        any.push(if word.chars().any(char::is_alphanumeric) {
            format!(r"\s{}\s", regex::escape(word))
        } else {
            regex::escape(d)
        });
    }
    any.extend(builtin.map(regex::escape));
    // The longest first, so " (feat. " is not taken for " feat. ".
    any.sort_by_key(|s| std::cmp::Reverse(s.len()));
    RegexBuilder::new(&any.join("|"))
        .case_insensitive(true)
        .size_limit(LARGEST_REGEX)
        .build()
        .map(Some)
        .map_err(|_| "those delimiters are too many together".into())
}

/// The delimiters used when a person names none.
pub fn builtin_delimiters() -> Vec<String> {
    crate::db::CREDIT_SEPARATORS.iter().map(|s| s.to_string()).collect()
}

// ── Running ──

/// A listen on its way to being recorded.
pub struct Draft<'a> {
    /// What would be recorded if nothing more happened.
    pub play: Play,
    /// As it arrived.
    pub sent: &'a Play,
    pub client: &'a str,
    /// The artist credit in one string, once `play.artist` is only its primary.
    pub joined: Option<String>,
    /// The review rule that holds it.
    pub review: Option<String>,
}

/// One step between arriving and being recorded.
pub trait Stage: Send + Sync {
    fn run(&self, d: &mut Draft<'_>);
}

/// What a listen was sent as, only where the rules changed it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sent {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

pub struct Prepared {
    pub play: Play,
    /// `scrobbles.artist_display`: the credit in one string, when it was split.
    pub joined: Option<String>,
    pub sent: Sent,
    /// Hold it for review, under this name.
    pub review: Option<String>,
}

fn holds(when: &[(About, Regex)], p: &Play, joined: Option<&str>, client: &str) -> bool {
    when.iter().all(|(about, m)| match about {
        About::Title => m.is_match(&p.title),
        About::Artist => {
            m.is_match(joined.unwrap_or(&p.artist))
                || p.artists.iter().flatten().any(|a| m.is_match(a))
        }
        About::Album => p.album.as_deref().is_some_and(|a| m.is_match(a)),
        About::Player => p.heard.player.as_deref().is_some_and(|v| m.is_match(v)),
        About::Service => p.heard.service.as_deref().is_some_and(|v| m.is_match(v)),
        About::Source => m.is_match(&p.source_name) || m.is_match(client),
    })
}

impl Stage for Edits {
    fn run(&self, d: &mut Draft<'_>) {
        for s in &self.0 {
            if !holds(&s.when, d.sent, None, d.client) {
                continue;
            }
            let kept = |v: &str| s.on(v).filter(|n| !n.is_empty());
            let p = &mut d.play;
            match s.field {
                Field::Title => p.title = kept(&p.title).unwrap_or_else(|| p.title.clone()),
                Field::Album => {
                    if let Some(n) = p.album.as_deref().and_then(|a| s.on(a)) {
                        p.album = Some(n).filter(|n| !n.is_empty());
                    }
                }
                Field::Artist => {
                    if let Some(n) = kept(&p.artist) {
                        p.artist = n;
                    }
                    if let Some(n) = p.album_artist.as_deref().and_then(kept) {
                        p.album_artist = Some(n);
                    }
                    // A name edited out of a list is out of it, with its MBID
                    // where the two lists line up; never the last one.
                    let Some(list) = p.artists.as_mut().filter(|l| !l.is_empty()) else { continue };
                    let new: Vec<_> =
                        list.iter().map(|a| s.on(a).unwrap_or_else(|| a.clone())).collect();
                    if new.iter().all(String::is_empty) {
                        continue;
                    }
                    if let Some(ids) = p.mbid_artist.as_mut().filter(|m| m.len() == new.len()) {
                        let mut i = new.iter();
                        ids.retain(|_| i.next().is_some_and(|n| !n.is_empty()));
                    }
                    *list = new.into_iter().filter(|n| !n.is_empty()).collect();
                }
            }
        }
    }
}

impl Credits {
    fn split(&self, s: &str) -> Vec<String> {
        if self.cut.is_none() && self.keep.is_empty() {
            return split_credit(s);
        }
        let kept: Vec<_> =
            self.keep.iter().flat_map(|k| k.find_iter(s)).map(|m| m.range()).collect();
        let builtin;
        let cut = match &self.cut {
            Some(c) => c,
            None => {
                static BUILTIN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
                    let mut all: Vec<_> =
                        crate::db::CREDIT_SEPARATORS.iter().map(|s| regex::escape(s)).collect();
                    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
                    RegexBuilder::new(&all.join("|")).case_insensitive(true).build().unwrap()
                });
                builtin = &*BUILTIN;
                builtin
            }
        };
        let (mut parts, mut from) = (Vec::new(), 0);
        for m in cut.find_iter(s) {
            if kept.iter().any(|k| m.start() < k.end && k.start < m.end()) {
                continue;
            }
            parts.push(&s[from..m.start()]);
            from = m.end();
        }
        parts.push(&s[from..]);
        crate::db::credit_names(parts)
    }

    /// Whom a title credits: "(feat. A & B)", or "ft. A" at its end.
    fn guests(&self, title: &str) -> Vec<String> {
        static GUESTS: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(
                r"(?i)[(\[]\s*(?:feat|ft|featuring|avec)\b\.?\s+([^)\]]+)[)\]]|\s(?:feat|ft|featuring)\b\.?\s+([^()\[\]]+)$",
            )
            .unwrap()
        });
        let Some(c) = GUESTS.captures(title) else { return Vec::new() };
        let names = c.get(1).or(c.get(2)).map(|m| m.as_str()).unwrap_or_default();
        self.split(names)
    }
}

impl Stage for Credits {
    fn run(&self, d: &mut Draft<'_>) {
        let split = |s: &str| if self.from_artist { self.split(s) } else { vec![s.into()] };
        // From the title as it was sent: an edit may have just removed them.
        let guests = if self.from_title { self.guests(&d.sent.title) } else { Vec::new() };
        d.joined = normalise_credit_by(&mut d.play, &split, self.split_lists, guests);
    }
}

impl Stage for Reviews {
    fn run(&self, d: &mut Draft<'_>) {
        let heard = d.play.heard.listened_ms;
        let held = self.0.iter().find(|h| {
            holds(&h.when, &d.play, d.joined.as_deref(), d.client)
                && h.heard_under.is_none_or(|s| heard.is_some_and(|ms| ms < i64::from(s) * 1000))
        });
        d.review = held.map(|h| h.name.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rules(v: serde_json::Value) -> Rules {
        Rules::compile(&serde_json::from_value(v).unwrap()).unwrap()
    }
    fn refused(v: serde_json::Value) -> String {
        Rules::compile(&serde_json::from_value(v).unwrap()).err().expect("refused")
    }
    fn play(title: &str, artist: &str, album: &str) -> Play {
        let mut p = Play::new(title.into(), artist.into(), 1, "s".into(), "plex".into());
        p.album = Some(album.into());
        p
    }
    fn names(p: &Prepared) -> Vec<String> {
        p.play.artists.clone().unwrap_or_else(|| vec![p.play.artist.clone()])
    }

    /// Without rules, a listen is recorded as it always was.
    #[test]
    fn no_rules_is_the_built_in_split_and_nothing_else() {
        for artist in [
            "A feat. B",
            "A (with B)",
            "A / B",
            "Earth, Wind & Fire",
            "AC/DC",
            "Various Artists",
            "A;B",
        ] {
            let sent = play("T (feat. Z)", artist, "Al");
            let mut plain = sent.clone();
            let joined = crate::db::normalise_credit(&mut plain);
            for r in [Rules::default(), rules(json!({}))] {
                let p = r.prepare(&sent, None);
                assert_eq!((&p.play.artist, &p.play.artists), (&plain.artist, &plain.artists));
                assert_eq!((p.joined, p.sent, p.review), (joined.clone(), Sent::default(), None));
            }
        }
    }

    /// The issue's own examples.
    #[test]
    fn the_issues_edits() {
        let r = rules(json!({"edits": [
            {"field": "title", "search": "badTerm"},
            {"field": "title", "search": "anotherTerm", "replace": "goodTerm"},
            {"field": "title", "search": r"/\s-\s滾石40\s(.+)$/i", "when": [{"field": "artist", "matches": "/Elephant Gym/"}]},
            {"field": "title", "search": r"/(\s-\s|\s)(feat\.(.+)|live|remastered(.+))$/i"},
            {"field": "artist", "search": "Boz Skaggs", "replace": "Boz Scaggs"},
            {"field": "artist", "search": r"/(.*?)(?<delim>\s*\/\s*)(.*$)/", "replace": "$1"},
            {"field": "album", "search": "Various Artists"}
        ]}));
        let title = |t: &str, a: &str| r.prepare(&play(t, a, "x"), None).play.title;
        assert_eq!(title("One badTerm two", "A"), "One two");
        assert_eq!(title("anotherTerm", "A"), "goodTerm");
        assert_eq!(title("Song - 滾石40 團", "Elephant Gym"), "Song");
        assert_eq!(title("Song - 滾石40 團", "Someone"), "Song - 滾石40 團");
        assert_eq!(title("Song - Remastered 2011", "A"), "Song");
        assert_eq!(title("Alive", "A"), "Alive");

        let p = r.prepare(&play("T", "Boz Skaggs", "Various Artists"), None);
        assert_eq!((p.play.artist.as_str(), p.play.album), ("Boz Scaggs", None));
        assert_eq!(p.sent.artist.as_deref(), Some("Boz Skaggs"));
        assert_eq!(p.sent.album.as_deref(), Some("Various Artists"));
        assert_eq!(p.sent.title, None);
        assert_eq!(names(&r.prepare(&play("T", "First / Second", "x"), None)), ["First"]);
    }

    #[test]
    fn a_rule_never_empties_a_title_or_an_artist() {
        let r = rules(json!({"edits": [
            {"field": "title", "search": "/.*/s"},
            {"field": "artist", "search": "/.+/"},
            {"field": "album", "search": "/.+/"}
        ]}));
        let mut sent = play("T", "A", "Al");
        sent.artists = Some(vec!["A".into(), "B".into()]);
        let p = r.prepare(&sent, None);
        assert_eq!((p.play.title.as_str(), p.play.artist.as_str()), ("T", "A"));
        assert_eq!((names(&p).len(), p.play.album), (2, None));
    }

    #[test]
    fn a_list_is_edited_name_by_name_and_keeps_its_ids_in_step() {
        let r = rules(json!({"edits": [
            {"field": "artist", "search": "/^Orchestra$/"},
            {"field": "artist", "search": "Skaggs", "replace": "Scaggs"}
        ]}));
        let mut sent = play("T", "Boz Skaggs", "Al");
        sent.artists = Some(["Boz Skaggs", "Orchestra", "C"].map(String::from).into());
        sent.mbid_artist = Some(["1", "2", "3"].map(String::from).into());
        sent.album_artist = Some("Boz Skaggs".into());
        let p = r.prepare(&sent, None).play;
        assert_eq!(p.artists.unwrap(), ["Boz Scaggs", "C"]);
        assert_eq!(p.mbid_artist.unwrap(), ["1", "3"]);
        assert_eq!(p.album_artist.as_deref(), Some("Boz Scaggs"));
    }

    #[test]
    fn delimiters_are_added_or_replaced_and_names_are_spared() {
        let split = |v: serde_json::Value, a: &str| {
            names(&rules(json!({ "artists": v })).prepare(&play("T", a, "x"), None))
        };
        let extra = json!({"delimiters_extra": ["&", ",", "x"], "ignore": ["Crosby, Stills, Nash & Young", "polo & pan"]});
        assert_eq!(split(extra.clone(), "A, B & C feat. D"), ["A", "B", "C", "D"]);
        assert_eq!(
            split(extra.clone(), "Crosby, Stills, Nash & Young"),
            ["Crosby, Stills, Nash & Young"]
        );
        assert_eq!(split(extra.clone(), "Polo & Pan & X"), ["Polo & Pan", "X"]);
        assert_eq!(split(extra.clone(), "Alex x Max"), ["Alex", "Max"]);
        assert_eq!(split(json!({"delimiters": ["|"]}), "A feat. B | C"), ["A feat. B", "C"]);
        assert_eq!(split(json!({"ignore": ["/^A . B$/"]}), "A / B"), ["A / B"]);
        assert_eq!(split(json!({"from_artist": false}), "A / B"), ["A / B"]);
    }

    /// What is forwarded: the edited credit, joined.
    #[test]
    fn a_split_credit_is_kept_joined_and_edited() {
        let r =
            rules(json!({"edits": [{"field": "artist", "search": "Skaggs", "replace": "Scaggs"}]}));
        let p = r.prepare(&play("T", "Boz Skaggs feat. B", "x"), None);
        assert_eq!(p.play.artist, "Boz Scaggs");
        assert_eq!(p.joined.as_deref(), Some("Boz Scaggs feat. B"));
        assert_eq!(p.sent.artist.as_deref(), Some("Boz Skaggs feat. B"));
    }

    #[test]
    fn guests_come_from_the_title_as_sent() {
        let r = rules(json!({
            "artists": {"from_title": true, "delimiters_extra": ["&"]},
            "edits": [{"field": "title", "search": r"/\s*\(feat\. .+\)/"}]
        }));
        let p = r.prepare(&play("Song (feat. B & C)", "A", "x"), None);
        assert_eq!(
            (p.play.title.as_str(), names(&p)),
            ("Song", vec!["A".into(), "B".into(), "C".into()])
        );
        assert_eq!((p.play.artist.as_str(), p.joined), ("A", None));
        assert_eq!(names(&r.prepare(&play("Song ft. B", "A", "x"), None)), ["A", "B"]);
        assert_eq!(names(&r.prepare(&play("Song [ft. A]", "A", "x"), None)), ["A"]);
        for t in ["Gift Shop", "Defeat Me", "Feat of Clay"] {
            assert_eq!(names(&r.prepare(&play(t, "A", "x"), None)), ["A"], "{t}");
        }
    }

    #[test]
    fn a_list_is_left_alone_unless_told() {
        let mut sent = play("T", "A & B", "x");
        sent.artists = Some(vec!["A & B".into(), "C".into()]);
        let on = |lists: bool| {
            let r = rules(json!({"artists": {"delimiters_extra": ["&"], "split_lists": lists}}));
            names(&r.prepare(&sent, None))
        };
        assert_eq!(on(false), ["A & B", "C"]);
        assert_eq!(on(true), ["A", "B", "C"]);
    }

    #[test]
    fn a_review_rule_reads_the_result_and_how_long_it_was_heard() {
        let r = rules(json!({
            "edits": [{"field": "title", "search": " (Remaster)"}],
            "review": [
                {"name": "Messy", "when": [{"field": "title", "matches": "/remaster/i"}, {"field": "source", "matches": "plex"}]},
                {"name": "Brief", "heard_under": 30}
            ]
        }));
        let held = |t: &str, ms: Option<i64>| {
            let mut p = play(t, "A", "x");
            p.heard.listened_ms = ms;
            r.prepare(&p, None).review
        };
        assert_eq!(held("Song [remaster]", None).as_deref(), Some("Messy"));
        assert_eq!(held("Song (Remaster)", None), None);
        assert_eq!(held("Song", Some(12_000)).as_deref(), Some("Brief"));
        assert_eq!(held("Song", Some(30_000)), None);
    }

    #[test]
    fn conditions_read_the_player_service_and_client() {
        let r = rules(json!({"edits": [
            {"field": "title", "search": "x", "replace": "y", "when": [{"field": "player", "matches": "Sonora"}, {"field": "service", "matches": "/tidal/i"}]},
            {"field": "title", "search": "q", "replace": "z", "when": [{"field": "source", "matches": "Starling"}]}
        ]}));
        let mut p = play("xq", "A", "x");
        assert_eq!(r.prepare(&p, Some("Starling 2")).play.title, "xz");
        p.heard.player = Some("Sonora 3".into());
        assert_eq!(r.prepare(&p, None).play.title, "xq");
        p.heard.service = Some("TIDAL".into());
        assert_eq!(r.prepare(&p, None).play.title, "yq");
    }

    #[test]
    fn what_cannot_run_is_refused_in_words() {
        let edit = |s: &str| refused(json!({"edits": [{"field": "title", "search": s}]}));
        assert!(edit("/(/").starts_with("edit 1: /(/: "), "{}", edit("/(/"));
        assert!(edit("/a/z").contains("flag z"));
        assert!(edit(r"/a(?=b)/").contains("look-around"), "{}", edit(r"/a(?=b)/"));
        assert!(edit(r"/(\w{900}){900}/").contains("too large"));
        assert!(edit("").contains("empty"));
        assert!(edit(&"a".repeat(501)).contains("longer"));
        assert!(refused(json!({"review": [{"name": "all"}]})).contains("every listen"));
        assert!(refused(json!({"artists": {"delimiters": [" "]}})).contains("delimiter"));
        let many: Vec<_> = (0..201).map(|_| "a").collect();
        assert!(refused(json!({"artists": {"ignore": many}})).contains("at most"));
        assert!(serde_json::from_value::<Document>(json!({"edit": []})).is_err(), "a typo is said");
    }

    #[test]
    fn replacements_read_as_javascripts() {
        for (js, want) in
            [("$1a", "${1}a"), ("$<n>-$&", "${n}-${0}"), ("$$5 $", "$$5 $$"), ("$x", "$$x")]
        {
            assert_eq!(replacement(js), want, "{js}");
        }
        let r = rules(json!({"edits": [{"field": "title", "search": "USD", "replace": "$1"}]}));
        assert_eq!(r.prepare(&play("USD", "A", "x"), None).play.title, "$1");
    }

    #[test]
    fn a_review_rule_reaches_back_a_day_at_most() {
        let under = |s: u32| {
            let doc: Document =
                serde_json::from_value(serde_json::json!({"review": [{"heard_under": s}]}))
                    .unwrap();
            Rules::compile(&doc).map(|_| ())
        };
        assert_eq!(under(86_400), Ok(()));
        assert!(under(86_401).unwrap_err().contains("at most 86400"));
        assert!(under(2_147_483_648).is_err());
    }
}
