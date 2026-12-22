//! The rack (`/artists`): every artist in a history as a cassette on a wall.
//!
//! Which of the five colours a cassette has comes from the genre tags on the
//! owner's own listens. The buckets are a hand-written table, chosen over
//! cutting Every Noise's axes, so they work on an instance with no genre map.

use crate::artist_map::HistoryArtist;

/// A cassette's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    French,
    Pop,
    Tamil,
    Rock,
    Other,
}

impl Family {
    pub const ALL: [Family; 5] =
        [Family::French, Family::Pop, Family::Tamil, Family::Rock, Family::Other];

    pub fn as_str(self) -> &'static str {
        match self {
            Family::French => "french",
            Family::Pop => "pop",
            Family::Tamil => "tamil",
            Family::Rock => "rock",
            Family::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.as_str() == s)
    }

    /// The bucket one genre tag belongs to.
    pub fn of_tag(tag: &str) -> Family {
        let tag = crate::rack::fold(tag);
        let has = |words: &[&str]| words.iter().any(|w| tag.contains(w));
        let word = |w: &str| tag.split(|c: char| !c.is_alphanumeric()).any(|t| t == w);
        // House made in France is house.
        let french = has(&["french", "quebec", "belgian"]) && !has(&["house", "touch", "electro"]);
        if french || has(&["chanson", "variete", "yeye", "ye-ye"]) {
            Family::French
        } else if has(&["tamil", "filmi", "kollywood", "carnatic"]) {
            Family::Tamil
        } else if has(&["rock", "metal", "grunge", "punk", "alternative", "shoegaze", "hardcore"])
            || word("emo")
        {
            Family::Rock
        } else if has(&["pop", "dance", "r&b", "rnb", "boy band", "girl group"]) {
            Family::Pop
        } else {
            Family::Other
        }
    }

    /// An artist's bucket, from the tags on their listens.
    ///
    /// French and Tamil describe where music is from, and are drowned by the
    /// "pop" beside them; a quarter of the tagged plays is enough for either.
    /// Otherwise the biggest bucket wins, a named one before "other" on a tie.
    pub fn of(tags: &[(String, i64)]) -> Family {
        let mut sums = [0i64; 5];
        for (tag, plays) in tags {
            sums[Family::of_tag(tag) as usize] += plays;
        }
        let total: i64 = sums.iter().sum();
        if total == 0 {
            return Family::Other;
        }
        for f in [Family::French, Family::Tamil] {
            if sums[f as usize] * 4 >= total {
                return f;
            }
        }
        [Family::Rock, Family::Pop, Family::Other]
            .into_iter()
            .rev()
            .max_by_key(|f| sums[*f as usize])
            .unwrap_or(Family::Other)
    }
}

/// Accents off and lower case, so Cœur files under C and Alizée under A.
pub fn fold(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.trim()
        .nfkd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(|c| c.to_lowercase())
        .collect::<String>()
        .replace('œ', "oe")
        .replace('æ', "ae")
        .replace('ø', "o")
        .replace('ł', "l")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Plays,
    Hours,
    Az,
    FirstHeard,
}

impl Sort {
    pub fn parse(s: &str) -> Option<Sort> {
        Some(match s {
            "plays" => Sort::Plays,
            "hours" => Sort::Hours,
            "az" => Sort::Az,
            "first_heard" => Sort::FirstHeard,
            _ => return None,
        })
    }
}

/// One cassette.
#[derive(Debug, Clone, PartialEq)]
pub struct Tape {
    pub key: String,
    pub name: String,
    pub plays: i64,
    pub seconds: i64,
    pub first_heard: i64,
    /// By plays, over the whole history, whatever the wall is sorted by.
    pub rank: i64,
    pub family: Family,
    fold: String,
}

/// Every artist in a history, most played first.
pub fn wall(artists: Vec<HistoryArtist>, times: &[(String, i64, i64)]) -> Vec<Tape> {
    let times: std::collections::HashMap<&str, (i64, i64)> =
        times.iter().map(|(k, s, f)| (k.as_str(), (*s, *f))).collect();
    let mut out: Vec<Tape> = artists
        .into_iter()
        .map(|a| {
            let (seconds, first_heard) = times.get(a.key.as_str()).copied().unwrap_or((0, 0));
            Tape {
                family: Family::of(&a.tags),
                fold: fold(&a.name),
                key: a.key,
                name: a.name,
                plays: a.plays,
                seconds,
                first_heard,
                rank: 0,
            }
        })
        .collect();
    out.sort_by(|a, b| b.plays.cmp(&a.plays).then_with(|| a.key.cmp(&b.key)));
    for (i, t) in out.iter_mut().enumerate() {
        t.rank = i as i64 + 1;
    }
    out
}

/// The wall as shelved: one family or all of them, in the order asked for.
pub fn shelve(wall: &[Tape], sort: Sort, family: Option<Family>) -> Vec<&Tape> {
    let mut out: Vec<&Tape> =
        wall.iter().filter(|t| family.is_none_or(|f| f == t.family)).collect();
    // Stable sorts over the play order, so equals stay most played first.
    match sort {
        Sort::Plays => {}
        Sort::Hours => out.sort_by_key(|t| std::cmp::Reverse(t.seconds)),
        Sort::Az => out.sort_by(|a, b| a.fold.cmp(&b.fold)),
        Sort::FirstHeard => out.sort_by_key(|t| t.first_heard),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(t: &[(&str, i64)]) -> Vec<(String, i64)> {
        t.iter().map(|(n, p)| (n.to_string(), *p)).collect()
    }

    #[test]
    fn an_artist_goes_in_the_bucket_their_tags_say() {
        for (t, want) in [
            (tags(&[("chanson française", 30), ("pop", 60), ("indie pop", 20)]), Family::French),
            (tags(&[("French House", 40), ("electronic", 40), ("disco", 9)]), Family::Other),
            (tags(&[("filmi", 10), ("pop", 20)]), Family::Tamil),
            (tags(&[("nu metal", 10), ("pop", 4)]), Family::Rock),
            (tags(&[("pop rock", 5), ("dance-pop", 9), ("soul", 3)]), Family::Pop),
            (tags(&[("jazz", 9), ("vocal jazz", 9), ("pop", 2)]), Family::Other),
            (tags(&[("Emo", 1)]), Family::Rock),
            (tags(&[("emotional", 1)]), Family::Other),
            (tags(&[("pop", 5), ("jazz", 5)]), Family::Pop),
            (tags(&[]), Family::Other),
        ] {
            assert_eq!(Family::of(&t), want, "{t:?}");
        }
    }

    #[test]
    fn accents_file_with_their_letter_and_equals_keep_the_play_order() {
        let a = |name: &str, plays| HistoryArtist {
            key: name.to_lowercase(),
            name: name.into(),
            plays,
            tags: vec![],
        };
        let w = wall(
            vec![
                a("Zaz", 9),
                a("Alizée", 5),
                a("Cœur de pirate", 7),
                a("Codeine", 1),
                a("abba", 5),
            ],
            &[("zaz".into(), 100, 50), ("abba".into(), 900, 10), ("alizée".into(), 100, 20)],
        );
        let names = |s, f| shelve(&w, s, f).iter().map(|t| t.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names(Sort::Az, None), ["abba", "Alizée", "Codeine", "Cœur de pirate", "Zaz"]);
        assert_eq!(names(Sort::Plays, None)[..3], ["Zaz", "Cœur de pirate", "abba"]);
        assert_eq!(names(Sort::Hours, None)[..3], ["abba", "Zaz", "Alizée"]);
        assert!(names(Sort::Az, Some(Family::Tamil)).is_empty());
        assert_eq!(w.iter().map(|t| t.rank).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
    }
}
