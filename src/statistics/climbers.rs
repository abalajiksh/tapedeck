//! Who moved up the all-time ranking over a window (#238).

use super::*;

const TOP: usize = 10;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsClimbers)]
pub struct Climbers {
    /// The window this is about, as `range` names it: the one asked for, or
    /// the current month (`2026-08`) for all time, which has no start to
    /// climb from.
    #[schema(example = "2026-08")]
    pub range: String,
    /// The ten artists who gained most places, most first. Only artists
    /// already played before the window, with at least 5 plays in it.
    pub top: Vec<Climb>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsClimb)]
pub struct Climb {
    #[serde(flatten)]
    pub item: Item,
    /// All-time place by plays when the window ended, or now. The same plays
    /// are the same place.
    #[schema(example = 12)]
    pub rank: i64,
    /// The same when it began.
    #[schema(example = 20)]
    pub previous: i64,
    /// Places between the two.
    #[schema(example = 8)]
    pub gained: i64,
    /// Plays in the window.
    pub plays: i64,
}

/// Everyone's place, 0 without plays.
fn places(plays: &[i64]) -> Vec<i64> {
    let mut sorted: Vec<i64> = plays.to_vec();
    sorted.sort_unstable();
    let above = |n: i64| (sorted.len() - sorted.partition_point(|&m| m <= n)) as i64;
    plays.iter().map(|&n| if n > 0 { above(n) + 1 } else { 0 }).collect()
}

pub fn climbers(h: &History, w: &Window) -> Climbers {
    let month = || {
        let now = crate::analytics::local(h.now, h.tz);
        Window::parse(Some(&now.format("%Y-%m").to_string()), h.now, h.tz)
    };
    let month = if w.start.is_none() { month() } else { None };
    let w = month.as_ref().unwrap_or(w);

    let count = |listens: &[Listen]| {
        let mut n = vec![0i64; h.artists.len()];
        listens.iter().flat_map(|l| h.credits(l)).for_each(|&a| n[a as usize] += 1);
        n
    };
    let before = count(w.start.map_or(&[][..], |s| h.between(None, Some(s))));
    let during = count(h.within(w));
    let after: Vec<i64> = before.iter().zip(&during).map(|(a, b)| a + b).collect();
    let (was, now) = (places(&before), places(&after));

    // One play to two is hundreds of places among everyone played once.
    let mut up: Vec<usize> = (0..h.artists.len())
        .filter(|&i| was[i] > now[i] && during[i] >= overview::TREND_FLOOR)
        .collect();
    up.sort_by_key(|&i| (now[i] - was[i], now[i], i));
    up.truncate(TOP);
    Climbers {
        range: w.key.clone(),
        top: up
            .into_iter()
            .map(|i| Climb {
                item: h.artists[i].clone(),
                rank: now[i],
                previous: was[i],
                gained: was[i] - now[i],
                plays: during[i],
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    /// `(artist, plays)` from `at` on.
    fn plays(at: i64, of: &[(&str, i64)]) -> Vec<StatRow> {
        let each = of.iter().flat_map(|&(a, n)| (0..n).map(move |_| a));
        each.enumerate().map(|(i, a)| row(at + i as i64, a, "x", None)).collect()
    }

    fn names(c: &Climbers) -> Vec<(&str, i64, i64, i64)> {
        c.top.iter().map(|c| (c.item.name.as_str(), c.previous, c.rank, c.gained)).collect()
    }

    /// December: A 20, B 10, C 8, D and E 1. January: D 12, C 5, E 2, New 30.
    fn two_months() -> History {
        let mut rows = plays(T0 - 20 * DAY, &[("A", 20), ("B", 10), ("C", 8), ("D", 1), ("E", 1)]);
        rows.extend(plays(T0, &[("D", 12), ("C", 5), ("E", 2), ("New", 30)]));
        history(rows, T0 + DAY)
    }

    #[test]
    fn a_climb_is_places_gained_between_the_start_and_the_end() {
        // Now: New 30, A 20, C and D 13, B 10, E 3. C stayed third: New came
        // in above. E's two plays are too few, and it fell anyway.
        let h = two_months();
        let c = climbers(&h, &window("2026-01", T0 + DAY));
        assert_eq!((c.range.as_str(), names(&c)), ("2026-01", vec![("D", 4, 3, 1)]));
        assert_eq!(c.top[0].plays, 12);
    }

    #[test]
    fn all_time_is_about_this_month_and_a_first_month_has_no_climbers() {
        let h = two_months();
        let c = climbers(&h, &window("all", T0 + DAY));
        assert_eq!((c.range.as_str(), names(&c)), ("2026-01", vec![("D", 4, 3, 1)]));
        // Nobody had a place before the first listen.
        assert!(climbers(&h, &window("2025-12", T0 + DAY)).top.is_empty());
        assert!(climbers(&history(vec![], T0), &window("all", T0)).top.is_empty());
    }

    #[test]
    fn a_past_window_ends_where_it_ended_and_few_plays_are_no_climb() {
        let mut rows = plays(T0 - 70 * DAY, &[("A", 9), ("B", 6), ("C", 1), ("D", 1), ("E", 1)]);
        rows.extend(plays(T0 - 20 * DAY, &[("C", 9), ("D", 5), ("E", 4)]));
        rows.extend(plays(T0, &[("D", 50)]));
        let h = history(rows, T0 + DAY);
        // December: C 10, A 9, B and D 6, E 5. January's fifty are not in it.
        let c = climbers(&h, &window("2025-12", T0 + DAY));
        assert_eq!(names(&c), [("C", 3, 1, 2)]);
        assert!(!names(&c).iter().any(|n| n.0 == "D"), "third before, third after");
    }

    #[test]
    fn ten_at_most_and_most_places_first() {
        // Twelve played twice, twelve played once: those all pass the others.
        let low: Vec<String> = (0..12).map(|i| format!("low{i}")).collect();
        let high: Vec<String> = (0..12).map(|i| format!("high{i}")).collect();
        let mut then: Vec<_> = high.iter().map(|a| (a.as_str(), 2)).collect();
        then.extend(low.iter().map(|a| (a.as_str(), 1)));
        let mut rows = plays(T0 - 20 * DAY, &then);
        let now: Vec<_> = low.iter().zip(5..).map(|(a, n)| (a.as_str(), n)).collect();
        rows.extend(plays(T0, &now));
        let c = climbers(&history(rows, T0 + DAY), &window("2026-01", T0 + DAY));
        assert_eq!(c.top.len(), 10);
        assert_eq!(names(&c)[..2], [("low11", 13, 1, 12), ("low10", 13, 2, 11)]);
        assert_eq!(names(&c)[9], ("low2", 13, 10, 3));
    }
}
