//! The facts a share image draws, lifted out of a report period.
//!
//! Typed rather than a `serde_json::Value` poked at from the drawing code, for
//! two reasons: the extraction happens in one place instead of a dozen, and the
//! composition becomes testable without a database behind it.
//!
//! **Nothing is computed here.** Every number comes from `reports()`, which the
//! image endpoint calls the way the MCP tools call handlers — so there is one
//! implementation of the fold and no second copy to drift from the page. A
//! share image that disagreed with the chapter it was shared from would be
//! worse than no share image.

use serde_json::Value;

/// A name and how many plays it got.
#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    pub name: String,
    pub plays: i64,
}

/// A track or record: what it is called, who made it, how often it played.
#[derive(Clone, Debug, PartialEq)]
pub struct Titled {
    pub title: String,
    pub artist: String,
    pub plays: i64,
}

/// Everything a card can draw. Which of it actually gets drawn is the size's
/// business — see `month`.
#[derive(Clone, Debug, Default)]
pub struct Card {
    pub label: String,
    pub plays: i64,
    pub hours: f64,
    pub avg_daily: i64,
    pub rank: i64,
    pub rank_of: i64,
    pub artists: i64,
    pub albums: i64,
    pub tracks: i64,
    /// The period's blended colour, straight from the report. Validated before
    /// it is painted — see `theme::period_colour`.
    pub colour: Option<String>,
    pub top_artist: Option<Named>,
    pub top_album: Option<Titled>,
    /// Name and share, biggest first.
    pub genres: Vec<(String, i64)>,
    pub on_repeat: Vec<Titled>,
    pub crush: Option<Named>,
    pub top_chain: Option<String>,

    // ── What a week and a year draw, and a month does not ──
    /// The track of the period. The week chapter leads with this where the
    /// month leads with a record, which is the design's own call: seven days
    /// often do not contain a record played end to end.
    pub top_track: Option<Titled>,
    /// Plays per sub-bucket — a week's seven days, a year's twelve months.
    /// **The chart a week and a year are actually shared for.**
    pub sub: Vec<i64>,
    pub sub_labels: Vec<String>,
    /// Artists heard for the first time. A year's headline discovery figure.
    pub new_artists: i64,
    /// Sides played off the shelf. Zero for anyone without one, and the stat
    /// row drops a zero rather than drawing it.
    pub sides: i64,
    /// The three biggest genres by name, and their share in each sub-bucket.
    /// Tracked by *name* across the whole period — see `layout::bands`.
    pub genre_bands: Option<(Vec<String>, Vec<Vec<f64>>)>,
    /// Listens marked as heard with somebody, and the population that is a
    /// count *of*. **Both travel or neither does**: `company` is null on
    /// everything nobody has tagged, so a bare share would report how the
    /// listening was *recorded* while appearing to report how it happened.
    pub company: Option<(i64, i64)>,

    // ── What the styled mixdowns draw (`mixdown::styles`) ──
    /// Unix seconds of the period's first and last listen.
    pub start: i64,
    pub end: i64,
    /// The IANA zone the period was bucketed in, for any date drawn.
    pub timezone: Option<String>,
    /// Plays per hour of the day, 0–23, in the user's zone. Empty when absent.
    pub clock: Vec<i64>,
    /// The five fingerprint axes, this period and the usual one, and how many
    /// periods the usual one rests on.
    pub fingerprint: Option<Fingerprint>,
    /// Chains by hours, biggest first.
    pub chains: Vec<Chain>,
    /// Gear by hours: (name, type, hours).
    pub gear: Vec<(String, String, f64)>,
    /// Chained listens whose source reported no length. While it is above
    /// zero every hour and minute figure is a floor, and is said as one.
    pub no_duration: i64,
    /// The most-spun sides: (title, artist, side, spins).
    pub shelf_rows: Vec<(String, String, String, i64)>,
    /// Hours of the listens marked as heard with somebody.
    pub company_hours: f64,
    /// How many people those listens were with. Their names are not read:
    /// a mixdown is made to be shared, and they did not agree to be in it.
    pub company_people: usize,
    /// The artists played most in those listens, from `company.artists`.
    pub company_artists: Vec<Named>,
    /// The period before: its label, plays, hours and sub-buckets.
    pub prev: Option<Prev>,
    pub milestones: Vec<String>,
    /// When the crush was first played (unix seconds), and their most-played
    /// record and track this period.
    pub crush_since: Option<i64>,
    pub crush_album: Option<Named>,
    pub crush_track: Option<Named>,
    pub top_artist_hours: f64,
    /// The five biggest of each, biggest first.
    pub top_artists: Vec<Named>,
    pub top_albums: Vec<Titled>,
    pub top_tracks: Vec<Titled>,
}

/// The fingerprint: axis names, this period, the usual period.
#[derive(Clone, Debug, PartialEq)]
pub struct Fingerprint {
    pub axes: Vec<String>,
    pub you: Vec<f64>,
    pub usual: Vec<f64>,
    pub usual_periods: i64,
}

/// A signal chain and what went through it.
#[derive(Clone, Debug, PartialEq)]
pub struct Chain {
    pub name: String,
    pub icon: String,
    pub hours: f64,
    pub plays: i64,
    /// (name, type), source first.
    pub components: Vec<(String, String)>,
}

/// The period before this one.
#[derive(Clone, Debug, PartialEq)]
pub struct Prev {
    pub label: String,
    pub plays: i64,
    pub hours: f64,
    pub sub: Vec<i64>,
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k)?.as_str().map(str::to_string)
}

fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn nums(v: Option<&Value>) -> Vec<i64> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().map(|n| n.as_i64().unwrap_or(0)).collect())
        .unwrap_or_default()
}

/// The genre bands, refused unless both halves are there and agree.
///
/// A names list with no shares would draw a key over nothing, and shares with
/// no names would draw stripes nobody can read. Either alone is an absence
/// rather than half a chart — the same call every other section here makes.
fn bands(v: Option<&Value>) -> Option<(Vec<String>, Vec<Vec<f64>>)> {
    let v = v?;
    let names: Vec<String> =
        v.get("names")?.as_array()?.iter().filter_map(|n| n.as_str().map(str::to_string)).collect();
    let shares: Vec<Vec<f64>> = v
        .get("shares")?
        .as_array()?
        .iter()
        .map(|col| {
            col.as_array()
                .map(|a| a.iter().map(|n| n.as_f64().unwrap_or(0.0)).collect())
                .unwrap_or_default()
        })
        .collect();
    (!names.is_empty() && shares.len() >= 2).then_some((names, shares))
}

fn arr(v: Option<&Value>) -> impl Iterator<Item = &Value> {
    v.and_then(Value::as_array).into_iter().flatten()
}

/// A crush's record or track: `{title, plays}`.
fn pick(v: Option<&Value>) -> Option<Named> {
    let v = v?;
    Some(Named { name: s(v, "title")?, plays: i(v, "plays") }).filter(|n| n.plays > 0)
}

/// The fingerprint, refused unless the three lists agree in length — a radar
/// with five names and four values would draw a spoke to nowhere.
fn fingerprint(v: Option<&Value>) -> Option<Fingerprint> {
    let v = v?;
    let f64s = |k: &str| -> Option<Vec<f64>> {
        Some(v.get(k)?.as_array()?.iter().filter_map(Value::as_f64).collect())
    };
    let axes: Vec<String> =
        v.get("axes")?.as_array()?.iter().filter_map(|a| a.as_str().map(str::to_string)).collect();
    let (you, usual) = (f64s("you")?, f64s("usual")?);
    (!axes.is_empty() && axes.len() == you.len() && you.len() == usual.len()).then(|| Fingerprint {
        axes,
        you,
        usual,
        usual_periods: i(v, "usual_periods"),
    })
}

fn named(v: Option<&Value>) -> Option<Named> {
    let v = v?;
    Some(Named { name: s(v, "name")?, plays: i(v, "plays") })
}

/// A track or record, which the report spells two ways: `top_album` carries
/// `name` while `on_repeat` carries `title`. Both are accepted here rather than
/// at each call site.
fn titled(v: Option<&Value>) -> Option<Titled> {
    let v = v?;
    let title = s(v, "title").or_else(|| s(v, "name"))?;
    Some(Titled { title, artist: s(v, "artist").unwrap_or_default(), plays: i(v, "plays") })
}

impl Card {
    /// Reads one element of the report's `periods` array.
    ///
    /// Every field is optional in the sense that matters: a period with no
    /// albums, no genres and no chain is an ordinary early month, not a broken
    /// payload, so a missing key is an absence and never an error. The card
    /// leaves the section out rather than drawing a heading over nothing.
    pub fn from_period(p: &Value) -> Card {
        Card {
            label: s(p, "label").unwrap_or_default(),
            plays: i(p, "plays"),
            hours: p.get("hours").and_then(Value::as_f64).unwrap_or(0.0),
            avg_daily: i(p, "avg_daily"),
            rank: i(p, "rank"),
            rank_of: i(p, "rank_of"),
            artists: i(p, "artists"),
            albums: i(p, "albums"),
            tracks: i(p, "tracks"),
            colour: s(p, "colour"),
            top_artist: named(p.get("top_artist")),
            top_album: titled(p.get("top_album")),
            genres: p
                .get("genres")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|g| Some((s(g, "name")?, i(g, "pct"))))
                        .filter(|(_, pct)| *pct > 0)
                        .collect()
                })
                .unwrap_or_default(),
            on_repeat: p
                .get("on_repeat")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|r| titled(Some(r))).collect())
                .unwrap_or_default(),
            crush: named(p.get("crush")),
            top_chain: s(p, "top_chain").filter(|c| !c.trim().is_empty()),
            top_track: titled(p.get("top_track")),
            sub: nums(p.get("sub")),
            sub_labels: p
                .get("sub_labels")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            new_artists: i(p, "new_artists"),
            sides: p.get("shelf").map(|sh| i(sh, "sides")).unwrap_or(0),
            genre_bands: bands(p.get("genre_bands")),
            company: p.get("company").and_then(|co| {
                let marked = i(co, "marked_plays");
                (marked > 0).then(|| (marked, i(co, "of_plays")))
            }),
            start: i(p, "start"),
            end: i(p, "end"),
            timezone: s(p, "timezone"),
            clock: {
                let c = nums(p.get("clock"));
                if c.len() == 24 {
                    c
                } else {
                    Vec::new()
                }
            },
            fingerprint: fingerprint(p.get("fingerprint")),
            chains: arr(p.pointer("/gear/chains"))
                .filter_map(|c| {
                    Some(Chain {
                        name: s(c, "name").filter(|n| !n.trim().is_empty())?,
                        icon: s(c, "icon").unwrap_or_default(),
                        hours: c.get("hours")?.as_f64()?,
                        plays: i(c, "plays"),
                        components: arr(c.get("components"))
                            .filter_map(|st| {
                                Some((s(st, "name")?, s(st, "type").unwrap_or_default()))
                            })
                            .collect(),
                    })
                })
                .collect(),
            gear: arr(p.pointer("/gear/items"))
                .filter_map(|g| {
                    Some((
                        s(g, "name")?,
                        s(g, "type").unwrap_or_default(),
                        g.get("hours")?.as_f64()?,
                    ))
                })
                .collect(),
            no_duration: p.get("gear").map(|g| i(g, "no_duration")).unwrap_or(0),
            shelf_rows: arr(p.pointer("/shelf/rows"))
                .filter_map(|r| {
                    Some((
                        s(r, "title")?,
                        s(r, "artist").unwrap_or_default(),
                        s(r, "side").unwrap_or_default(),
                        i(r, "spins"),
                    ))
                })
                .filter(|r| r.3 > 0)
                .collect(),
            company_hours: p
                .pointer("/company/marked_hours")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            company_people: arr(p.pointer("/company/people")).count(),
            company_artists: arr(p.pointer("/company/artists"))
                .filter_map(|a| named(Some(a)))
                .collect(),
            prev: p.get("prev").filter(|v| v.is_object()).map(|v| Prev {
                label: s(v, "label").unwrap_or_default(),
                plays: i(v, "plays"),
                hours: v.get("hours").and_then(Value::as_f64).unwrap_or(0.0),
                sub: nums(v.get("sub")),
            }),
            milestones: arr(p.get("milestones"))
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect(),
            crush_since: p.pointer("/crush/since").and_then(Value::as_i64).filter(|t| *t > 0),
            crush_album: pick(p.pointer("/crush/album")),
            crush_track: pick(p.pointer("/crush/track")),
            top_artist_hours: p.pointer("/top_artist/hours").and_then(Value::as_f64).unwrap_or(0.0),
            top_artists: arr(p.get("top_artists")).filter_map(|a| named(Some(a))).collect(),
            top_albums: arr(p.get("top_albums")).filter_map(|a| titled(Some(a))).collect(),
            top_tracks: arr(p.get("top_tracks")).filter_map(|t| titled(Some(t))).collect(),
        }
    }

    /// A moment of the period as the user's calendar has it: "16 November".
    pub fn day_month(&self, at: i64) -> Option<String> {
        self.local(at, "%-d %B")
    }

    /// A moment in the user's zone, formatted with chrono's `fmt`. `None`
    /// without a zone: a date drawn in UTC would be a day out for every
    /// late-night listen east of Greenwich.
    pub fn local(&self, at: i64, fmt: &str) -> Option<String> {
        use chrono::TimeZone;
        let tz: chrono_tz::Tz = self.timezone.as_deref()?.parse().ok()?;
        let dt = tz.timestamp_opt(at, 0).single()?;
        Some(dt.format(fmt).to_string())
    }

    /// Every hour and minute figure is a floor while some listen had no
    /// reported length: it can only be higher.
    pub fn hours_are_a_floor(&self) -> bool {
        self.no_duration > 0
    }

    /// The letter that stands in for a picture.
    ///
    /// The report payload carries **no artwork** and that is not an omission to
    /// work around: portraits exist only for artists found in the user's own
    /// library, and Reports already decided the giant initial is the *design*
    /// rather than a placeholder for a photo that never arrives. Drawing it
    /// here keeps the share consistent with the chapter and keeps the render
    /// free of any network call.
    pub fn initial(name: &str) -> String {
        name.chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "·".to_string())
    }
}

/// One full card per unit, for the tests and for the images the ignored
/// `render_the_cards_to_look_at` writes out.
///
/// **One fixture rather than one per test module.** The pictures somebody looks
/// at and the cards the guards assert on have to be the same cards, or the
/// thing that was eyeballed is not the thing that is protected.
#[cfg(test)]
impl Card {
    pub(crate) fn sample(unit: super::layout::Unit) -> Card {
        use super::layout::Unit;
        let base = Card {
            colour: Some("#a18430".into()),
            top_artist: Some(Named { name: "Cœur de pirate".into(), plays: 612 }),
            top_album: Some(Titled {
                title: "Blonde".into(),
                artist: "Cœur de pirate".into(),
                plays: 96,
            }),
            top_track: Some(Titled {
                title: "Comme des enfants".into(),
                artist: "Cœur de pirate".into(),
                plays: 41,
            }),
            crush: Some(Named { name: "Clara Luciani".into(), plays: 63 }),
            top_chain: Some("Desk2 · HD 650".into()),
            // What the styled mixdowns draw.
            start: 1_767_222_000,
            end: 1_796_079_000,
            timezone: Some("Europe/Berlin".into()),
            clock: vec![
                61, 46, 48, 49, 36, 40, 52, 67, 69, 52, 57, 57, 70, 81, 88, 87, 89, 100, 99, 90,
                89, 85, 77, 64,
            ],
            fingerprint: Some(Fingerprint {
                axes: ["Variety", "Repeat", "Discovery", "Spread", "Runs"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                you: vec![0.03, 0.71, 0.42, 0.95, 0.69],
                usual: vec![0.02, 0.78, 0.46, 0.97, 0.44],
                usual_periods: 3,
            }),
            chains: vec![
                Chain {
                    name: "Desk2 · HD 650".into(),
                    icon: "headphones".into(),
                    hours: 412.5,
                    plays: 7_310,
                    components: vec![
                        ("Desk2".into(), "source".into()),
                        ("Modi+".into(), "dac".into()),
                        ("Magni".into(), "amp".into()),
                        ("HD 650".into(), "transducer".into()),
                    ],
                },
                Chain {
                    name: "Vinyl evenings".into(),
                    icon: "turntable".into(),
                    hours: 37.3,
                    plays: 630,
                    components: vec![
                        ("LP60".into(), "source".into()),
                        ("Sys".into(), "amp".into()),
                        ("MR4".into(), "transducer".into()),
                    ],
                },
                Chain {
                    name: "Commute".into(),
                    icon: "phone".into(),
                    hours: 26.7,
                    plays: 512,
                    components: Vec::new(),
                },
            ],
            gear: vec![
                ("HD 650".into(), "transducer".into(), 412.5),
                ("Magni".into(), "amp".into(), 412.5),
                ("MR4".into(), "transducer".into(), 37.3),
            ],
            shelf_rows: vec![
                ("Blonde".into(), "Cœur de pirate".into(), "B".into(), 12),
                ("Blonde".into(), "Cœur de pirate".into(), "A".into(), 9),
                ("Roi & <Reine>".into(), "Clara Luciani".into(), "A".into(), 5),
            ],
            company_hours: 21.4,
            company_people: 3,
            company_artists: vec![
                Named { name: "Cœur de pirate".into(), plays: 120 },
                Named { name: "Clara Luciani".into(), plays: 64 },
                Named { name: "Simon & Garfunkel".into(), plays: 31 },
            ],
            milestones: vec!["20,000th listen".into()],
            crush_since: Some(1_795_215_000),
            crush_album: Some(Named { name: "Sainte-Victoire".into(), plays: 41 }),
            crush_track: Some(Named { name: "La grenade".into(), plays: 17 }),
            top_artist_hours: 102.4,
            top_artists: vec![
                Named { name: "Cœur de pirate".into(), plays: 612 },
                Named { name: "Clara Luciani".into(), plays: 401 },
                Named { name: "Simon & Garfunkel".into(), plays: 287 },
                Named { name: "아이유".into(), plays: 150 },
            ],
            top_albums: vec![
                Titled { title: "Blonde".into(), artist: "Cœur de pirate".into(), plays: 96 },
                Titled {
                    title: "en cas de tempête, ce jardin sera fermé.".into(),
                    artist: "Cœur de pirate".into(),
                    plays: 71,
                },
                Titled {
                    title: "Sainte-Victoire".into(),
                    artist: "Clara Luciani".into(),
                    plays: 41,
                },
            ],
            top_tracks: vec![
                Titled {
                    title: "Comme des enfants".into(),
                    artist: "Cœur de pirate".into(),
                    plays: 41,
                },
                Titled { title: "꽃".into(), artist: "JISOO".into(), plays: 33 },
                Titled { title: "La grenade".into(), artist: "Clara Luciani".into(), plays: 17 },
            ],
            ..Default::default()
        };
        match unit {
            Unit::Week => Card {
                label: "Week of 17 August".into(),
                plays: 312,
                hours: 16.4,
                avg_daily: 45,
                rank: 3,
                rank_of: 61,
                artists: 48,
                albums: 61,
                tracks: 190,
                sub: vec![41, 62, 18, 0, 77, 58, 56],
                sub_labels: ["M", "T", "W", "T", "F", "S", "S"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                top_track: Some(Titled {
                    title: "Comme des enfants".into(),
                    artist: "Cœur de pirate".into(),
                    plays: 9,
                }),
                top_artist_hours: 2.9,
                // A week's top artist cannot out-play the week. The fixture is
                // what the pictures are eyeballed against, so an incoherent one
                // teaches the wrong lesson about the layout.
                top_artist: Some(Named { name: "Cœur de pirate".into(), plays: 44 }),
                crush: Some(Named { name: "Clara Luciani".into(), plays: 21 }),
                prev: Some(Prev {
                    label: "Week of 10 August".into(),
                    plays: 280,
                    hours: 14.2,
                    sub: vec![30, 51, 40, 22, 60, 41, 36],
                }),
                ..base
            },
            Unit::Month => Card {
                label: "August 2026".into(),
                plays: 4182,
                hours: 214.6,
                avg_daily: 135,
                rank: 2,
                rank_of: 14,
                artists: 214,
                albums: 318,
                tracks: 902,
                genres: vec![
                    ("dance-pop".into(), 41),
                    ("chanson".into(), 22),
                    ("french pop".into(), 14),
                    ("indie poptimism".into(), 8),
                ],
                on_repeat: vec![
                    Titled {
                        title: "Comme des enfants".into(),
                        artist: "Cœur de pirate".into(),
                        plays: 9,
                    },
                    Titled {
                        title: "Ne m'appelle pas Fanny".into(),
                        artist: "Clara Luciani".into(),
                        plays: 7,
                    },
                    Titled {
                        title: "Place de la République".into(),
                        artist: "Cœur de pirate".into(),
                        plays: 6,
                    },
                ],
                sub: vec![980, 1140, 760, 1002, 300],
                sub_labels: ["W1", "W2", "W3", "W4", "W5"].iter().map(|s| s.to_string()).collect(),
                top_artist_hours: 31.0,
                prev: Some(Prev {
                    label: "July 2026".into(),
                    plays: 4_420,
                    hours: 230.0,
                    sub: vec![1000, 1100, 900, 1020, 400],
                }),
                ..base
            },
            Unit::Year => Card {
                label: "2026".into(),
                plays: 21_390,
                hours: 1_204.5,
                avg_daily: 71,
                rank: 1,
                rank_of: 4,
                artists: 812,
                albums: 1_144,
                tracks: 4_902,
                new_artists: 214,
                sides: 63,
                company: Some((418, 21_390)),
                sub: vec![1400, 1810, 2100, 1520, 1980, 2210, 1740, 1650, 1900, 2050, 1780, 1250],
                sub_labels: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                genre_bands: Some((
                    vec!["dance-pop".into(), "chanson".into(), "french pop".into()],
                    (0..12).map(|i| vec![40.0 + i as f64, 22.0, 14.0, 24.0]).collect(),
                )),
                top_artist: Some(Named { name: "Cœur de pirate".into(), plays: 2_870 }),
                top_album: Some(Titled {
                    title: "Blonde".into(),
                    artist: "Cœur de pirate".into(),
                    plays: 412,
                }),
                crush: Some(Named { name: "Clara Luciani".into(), plays: 631 }),
                prev: Some(Prev {
                    label: "2025".into(),
                    plays: 9_870,
                    hours: 597.0,
                    sub: vec![900, 850, 870, 760, 700, 690, 810, 200, 180, 840, 790, 780],
                }),
                no_duration: 12,
                ..base
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The report spells a record's name `name` and a track's `title`, and the
    /// card reads both. Getting this wrong is silent — the title comes out
    /// empty and the row renders as a play count with nothing beside it.
    #[test]
    fn a_record_and_a_track_are_both_read_though_the_report_spells_them_differently() {
        let p = json!({
            "top_album": { "name": "Blonde", "artist": "Cœur de pirate", "plays": 96 },
            "on_repeat": [{ "title": "Comme des enfants", "artist": "Cœur de pirate", "plays": 9 }],
        });
        let c = Card::from_period(&p);
        assert_eq!(c.top_album.unwrap().title, "Blonde");
        assert_eq!(c.on_repeat[0].title, "Comme des enfants");
    }

    /// An early month with nothing but listens is an ordinary period, not a
    /// broken payload — the card must come back empty-handed rather than
    /// inventing zeros to draw headings over.
    #[test]
    fn a_period_with_nothing_in_it_is_an_absence_and_not_an_error() {
        let c = Card::from_period(&json!({ "label": "March 2019", "plays": 12 }));
        assert_eq!(c.label, "March 2019");
        assert_eq!(c.plays, 12);
        assert!(c.top_artist.is_none() && c.top_album.is_none());
        assert!(c.genres.is_empty() && c.on_repeat.is_empty());
        assert!(c.colour.is_none() && c.top_chain.is_none());
    }

    /// A genre at 0% is dropped rather than drawn as a bar with no width and a
    /// name beside it, which reads as a rendering fault.
    #[test]
    fn a_genre_nobody_played_is_left_out_rather_than_drawn_flat() {
        let p = json!({ "genres": [
            { "name": "dance-pop", "pct": 41 },
            { "name": "chanson",   "pct": 0  },
        ]});
        assert_eq!(Card::from_period(&p).genres, vec![("dance-pop".to_string(), 41)]);
    }

    /// The initial skips punctuation, so a record called "…And Justice for All"
    /// gets an A rather than an ellipsis, and never panics on a name that has
    /// no letters in it at all.
    #[test]
    fn the_initial_is_the_first_letter_and_not_the_first_character() {
        assert_eq!(Card::initial("Burial"), "B");
        assert_eq!(Card::initial("…And Justice for All"), "A");
        assert_eq!(Card::initial("cœur de pirate"), "C");
        assert_eq!(Card::initial("!!!"), "·");
        assert_eq!(Card::initial(""), "·");
    }
}
