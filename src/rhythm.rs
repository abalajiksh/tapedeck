//! When someone listens (#205): days in a row, the busiest week, how often it
//! is something they had already played, and one record's or artist's plays by
//! day. Days are the user's own calendar days, never UTC's.

use chrono::{Datelike, Duration, NaiveDate, TimeZone};
use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;

/// Days in a row with at least one listen.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Streak {
    pub days: i64,
    /// `YYYY-MM-DD`, in your timezone.
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub from: NaiveDate,
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub to: NaiveDate,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct BusiestWeek {
    /// The first day of the week, by your week start.
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub from: NaiveDate,
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub to: NaiveDate,
    pub plays: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct DayPlays {
    /// `YYYY-MM-DD`, in your timezone.
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub day: NaiveDate,
    pub plays: i64,
}

/// The longest stretch without a play between two plays.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Gap {
    /// The last day before it.
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub from: NaiveDate,
    /// The day it ended.
    #[serde(serialize_with = "iso")]
    #[schema(value_type = String, format = Date)]
    pub to: NaiveDate,
    pub days: i64,
}

/// One album's or artist's plays over time.
#[derive(Debug, Default, Serialize, ToSchema)]
#[schema(as = PlaysTimeline)]
pub struct Timeline {
    /// Every day with a play, oldest first. Days without one are left out.
    pub days: Vec<DayPlays>,
    pub plays: i64,
    /// Of `plays`, those of a track that had been played before.
    pub repeats: i64,
    /// Absent under two days with a play.
    pub longest_gap: Option<Gap>,
    /// Days since the last play. Absent without any.
    pub quiet_days: Option<i64>,
    /// The day your weeks start on, 0 for Sunday: for grouping `days`.
    pub week_start: u32,
}

pub type Days = BTreeMap<NaiveDate, i64>;

fn iso<S: serde::Serializer>(d: &NaiveDate, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

/// Plays per local day.
pub fn by_day(stamps: impl IntoIterator<Item = i64>, tz: chrono_tz::Tz) -> Days {
    let mut days = Days::new();
    for ts in stamps {
        if let Some(t) = tz.timestamp_opt(ts, 0).single() {
            *days.entry(t.date_naive()).or_default() += 1;
        }
    }
    days
}

/// Every run of consecutive days, oldest first.
fn runs(days: &Days) -> Vec<Streak> {
    let mut out: Vec<Streak> = Vec::new();
    for &d in days.keys() {
        match out.last_mut() {
            Some(s) if s.to + Duration::days(1) == d => {
                s.to = d;
                s.days += 1;
            }
            _ => out.push(Streak { days: 1, from: d, to: d }),
        }
    }
    out
}

/// The longest run, the latest one on a tie.
pub fn longest_streak(days: &Days) -> Option<Streak> {
    runs(days).into_iter().max_by_key(|s| (s.days, s.to))
}

/// The run still going. Yesterday's counts: today is not over.
pub fn current_streak(days: &Days, today: NaiveDate) -> Option<Streak> {
    runs(days).pop().filter(|s| s.to >= today - Duration::days(1))
}

/// The calendar week with the most plays, the latest one on a tie.
/// `week_start` is 0 for Sunday.
pub fn busiest_week(days: &Days, week_start: u32) -> Option<BusiestWeek> {
    let mut weeks = Days::new();
    for (&d, n) in days {
        let back = (d.weekday().num_days_from_sunday() + 7 - week_start % 7) % 7;
        *weeks.entry(d - Duration::days(back.into())).or_default() += n;
    }
    weeks.into_iter().max_by_key(|&(d, n)| (n, d)).map(|(from, plays)| BusiestWeek {
        from,
        to: from + Duration::days(6),
        plays,
    })
}

/// `rows` are `(timestamp, folded title)`.
pub fn timeline(
    rows: &[(i64, String)],
    tz: chrono_tz::Tz,
    week_start: u32,
    today: NaiveDate,
) -> Timeline {
    let days = by_day(rows.iter().map(|r| r.0), tz);
    let tracks: std::collections::HashSet<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    let played: Vec<NaiveDate> = days.keys().copied().collect();
    Timeline {
        week_start,
        plays: rows.len() as i64,
        repeats: (rows.len() - tracks.len()) as i64,
        longest_gap: played
            .windows(2)
            .map(|w| Gap { from: w[0], to: w[1], days: (w[1] - w[0]).num_days() })
            .max_by_key(|g| (g.days, g.to)),
        quiet_days: played.last().map(|&d| (today - d).num_days().max(0)),
        days: days.into_iter().map(|(day, plays)| DayPlays { day, plays }).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }
    fn days(list: &[(&str, i64)]) -> Days {
        list.iter().map(|&(d, n)| (day(d), n)).collect()
    }

    #[test]
    fn a_streak_is_days_in_a_row_and_yesterdays_still_runs() {
        let d = days(&[
            ("2026-01-30", 1),
            ("2026-01-31", 9),
            ("2026-02-01", 1),
            ("2026-02-10", 1),
            ("2026-02-11", 1),
        ]);
        let long = longest_streak(&d).unwrap();
        assert_eq!((long.days, long.from, long.to), (3, day("2026-01-30"), day("2026-02-01")));
        assert_eq!(current_streak(&d, day("2026-02-11")).unwrap().days, 2);
        assert_eq!(current_streak(&d, day("2026-02-12")).unwrap().days, 2);
        assert_eq!(current_streak(&d, day("2026-02-13")), None);
        assert_eq!(longest_streak(&Days::new()), None);
    }

    #[test]
    fn a_week_starts_where_the_listener_says() {
        // 1 Feb 2026 is a Sunday.
        let d = days(&[("2026-01-31", 4), ("2026-02-01", 5), ("2026-02-02", 6)]);
        let monday = busiest_week(&d, 1).unwrap();
        assert_eq!((monday.from, monday.plays), (day("2026-01-26"), 9));
        let sunday = busiest_week(&d, 0).unwrap();
        assert_eq!(
            (sunday.from, sunday.to, sunday.plays),
            (day("2026-02-01"), day("2026-02-07"), 11)
        );
    }

    #[test]
    fn days_are_the_listeners_own() {
        // 23:30 UTC is the next day in Berlin.
        let ts = chrono::Utc.with_ymd_and_hms(2026, 3, 1, 23, 30, 0).unwrap().timestamp();
        assert!(by_day([ts], chrono_tz::Europe::Berlin).contains_key(&day("2026-03-02")));
        assert!(by_day([ts], chrono_tz::UTC).contains_key(&day("2026-03-01")));
    }

    #[test]
    fn a_timeline_counts_repeats_and_the_longest_wait() {
        let at = |d: u32| chrono::Utc.with_ymd_and_hms(2026, 1, d, 12, 0, 0).unwrap().timestamp();
        let rows: Vec<(i64, String)> =
            [(1, "a"), (1, "b"), (4, "a"), (20, "a")].map(|(d, t)| (at(d), t.to_string())).into();
        let t = timeline(&rows, chrono_tz::UTC, 1, day("2026-01-25"));
        assert_eq!((t.plays, t.repeats, t.quiet_days), (4, 2, Some(5)));
        assert_eq!(t.longest_gap.unwrap().days, 16);
        assert_eq!(t.days[0], DayPlays { day: day("2026-01-01"), plays: 2 });
        let none = timeline(&[], chrono_tz::UTC, 1, day("2026-01-25"));
        assert_eq!((none.plays, none.quiet_days, none.longest_gap), (0, None, None));
    }
}
