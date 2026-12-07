//! Minimal 5-field cron expression parser (`minute hour day-of-month
//! month day-of-week`) with `next_after` computation, used by the
//! scheduler subsystem (plan 1796658886857 Axis 3) to derive a
//! schedule's `next_run_at`.
//!
//! Supported syntax per field: `*`, `*/n`, `a`, `a-b`, `a-b/n`, comma
//! lists of those, plus case-insensitive 3-letter English names for
//! months (`jan`..`dec`) and weekdays (`sun`..`sat`). Day-of-week
//! accepts `0`-`7` with both `0` and `7` meaning Sunday. Standard cron
//! semantics apply: when both day-of-month and day-of-week are
//! restricted, a day matches if *either* matches; otherwise both must
//! match.
//!
//! The parser is deliberately dependency-light (no `cron` crate) so
//! the workspace lockfile stays unchanged; the accepted grammar is the
//! portable POSIX 5-field subset, which is what the UI exposes.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minute: Field, // 0-59
    hour: Field,   // 0-23
    dom: Field,    // 1-31
    month: Field,  // 1-12
    dow: Field,    // 0-6, 0 = Sunday
}

/// Bitset over the field's value range; `any` short-circuits the bit
/// test and records that the field was `*` (needed for the dom/dow
/// OR rule).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    any: bool,
    bits: u64,
}

impl Field {
    fn contains(&self, v: u64) -> bool {
        // `any` is NOT consulted here: a `*` field has every bit set,
        // and `*/n` must only match its stepped values. `any` exists
        // solely for the dom/dow OR rule in `day_matches`.
        v < 64 && (self.bits >> v) & 1 == 1
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CronError {
    #[error(
        "cron expression must have exactly 5 fields (minute hour day-of-month month day-of-week)"
    )]
    FieldCount,
    #[error("empty field in cron expression")]
    EmptyField,
    #[error(
        "invalid cron field `{0}`: expected `*`, `a`, `a-b`, `*/n` or `a-b/n`, or a comma list"
    )]
    BadField(String),
    #[error("value `{0}` out of range for this cron field")]
    OutOfRange(String),
}

fn parse_value(
    token: &str,
    min: u64,
    max: u64,
    names: Option<&[(&str, u64)]>,
) -> Result<u64, CronError> {
    if let Some(names) = names {
        let lower = token.to_ascii_lowercase();
        if let Some((_, v)) = names.iter().find(|(n, _)| *n == lower) {
            return Ok(*v);
        }
    }
    token
        .parse::<u64>()
        .map_err(|_| CronError::BadField(token.to_string()))
        .and_then(|v| {
            if v < min || v > max {
                Err(CronError::OutOfRange(token.to_string()))
            } else {
                Ok(v)
            }
        })
}

const MONTH_NAMES: [(&str, u64); 12] = [
    ("jan", 1),
    ("feb", 2),
    ("mar", 3),
    ("apr", 4),
    ("may", 5),
    ("jun", 6),
    ("jul", 7),
    ("aug", 8),
    ("sep", 9),
    ("oct", 10),
    ("nov", 11),
    ("dec", 12),
];
const DOW_NAMES: [(&str, u64); 7] = [
    ("sun", 0),
    ("mon", 1),
    ("tue", 2),
    ("wed", 3),
    ("thu", 4),
    ("fri", 5),
    ("sat", 6),
];

/// Parse one field into a [`Field`]. `min`/`max` bound the plain
/// numeric range; `names` maps 3-letter names onto values (used for
/// month and day-of-week).
fn parse_field(
    raw: &str,
    min: u64,
    max: u64,
    names: Option<&[(&str, u64)]>,
) -> Result<Field, CronError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(CronError::EmptyField);
    }
    let mut bits: u64 = 0;
    let mut any = false;
    for item in raw.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return Err(CronError::EmptyField);
        }
        // Split off an optional `/step` suffix.
        let (range_part, step) = match item.split_once('/') {
            Some((r, s)) => {
                let step: u64 = s
                    .parse()
                    .map_err(|_| CronError::BadField(item.to_string()))?;
                if step == 0 {
                    return Err(CronError::BadField(item.to_string()));
                }
                (r, step)
            }
            None => (item, 1),
        };
        let (lo_raw, hi_raw) = if range_part == "*" {
            any = true;
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            (
                parse_value(a, min, max, names)?,
                parse_value(b, min, max, names)?,
            )
        } else {
            let v = parse_value(range_part, min, max, names)?;
            // `a/n` means `a-max/n` in classic cron.
            if item.contains('/') { (v, max) } else { (v, v) }
        };
        if lo_raw > hi_raw {
            return Err(CronError::BadField(item.to_string()));
        }
        let mut v = lo_raw;
        while v <= hi_raw {
            bits |= 1u64 << v;
            v += step;
        }
    }
    Ok(Field { any, bits })
}

/// Parse a 5-field cron expression. Whitespace-separated fields;
/// surrounding whitespace is ignored.
pub fn parse(expr: &str) -> Result<CronExpr, CronError> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(CronError::FieldCount);
    }
    let minute = parse_field(fields[0], 0, 59, None)?;
    let hour = parse_field(fields[1], 0, 23, None)?;
    let dom = parse_field(fields[2], 1, 31, None)?;
    let month = parse_field(fields[3], 1, 12, Some(&MONTH_NAMES))?;
    let mut dow = parse_field(fields[4], 0, 7, Some(&DOW_NAMES))?;
    // `7` is an alias for Sunday (`0`).
    if dow.contains(7) {
        dow.bits |= 1;
    }
    Ok(CronExpr {
        minute,
        hour,
        dom,
        month,
        dow,
    })
}

/// How far `next_after` searches before giving up (5 years covers the
/// rarest valid expression, `0 0 29 2 *`, across a leap-year gap).
const MAX_SEARCH_DAYS: i64 = 366 * 5 + 2;

impl CronExpr {
    fn day_matches(&self, day: NaiveDate) -> bool {
        let dom_ok = self.dom.contains(day.day() as u64);
        let dow_ok = self
            .dow
            .contains(day.weekday().num_days_from_sunday() as u64);
        // Vixie-cron rule: restricted dom AND dow → OR; otherwise AND.
        if !self.dom.any && !self.dow.any {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok && self.month.contains(day.month() as u64)
        }
    }

    /// Next activation strictly after `from`, in UTC. Returns `None`
    /// when no occurrence exists within the 5-year search horizon
    /// (only possible for impossible expressions like `0 0 31 2 *`).
    pub fn next_after(&self, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
        // Start at the first whole minute strictly after `from`.
        let mut start = from
            .with_second(0)
            .and_then(|d| d.with_nanosecond(0))
            .unwrap_or(from)
            + chrono::Duration::minutes(1);
        let start_day = start.date_naive();
        let mut day = start_day;
        for _ in 0..MAX_SEARCH_DAYS {
            if self.day_matches(day) {
                // Candidate time-of-day lower bound: on the first day
                // we cannot go below `start`'s time; later days start
                // at 00:00.
                let min_hour = if day == start_day { start.hour() } else { 0 };
                for h in 0..24u32 {
                    if h < min_hour || !self.hour.contains(h as u64) {
                        continue;
                    }
                    let min_minute = if day == start_day && h == start.hour() {
                        start.minute()
                    } else {
                        0
                    };
                    for m in 0..60u32 {
                        if m < min_minute || !self.minute.contains(m as u64) {
                            continue;
                        }
                        let naive =
                            NaiveDateTime::new(day, chrono::NaiveTime::from_hms_opt(h, m, 0)?);
                        return Some(DateTime::from_naive_utc_and_offset(naive, Utc));
                    }
                }
            }
            day = day.succ_opt()?;
            start = DateTime::from_naive_utc_and_offset(
                NaiveDateTime::new(day, chrono::NaiveTime::from_hms_opt(0, 0, 0)?),
                Utc,
            );
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn every_minute_advances_one_minute() {
        let c = parse("* * * * *").unwrap();
        let from = at(2026, 12, 7, 10, 30);
        assert_eq!(c.next_after(from).unwrap(), at(2026, 12, 7, 10, 31));
    }

    #[test]
    fn step_and_list() {
        let c = parse("*/15 9-17 * * *").unwrap();
        // 10:07 → next is 10:15 (minutes step), hour range respected.
        assert_eq!(
            c.next_after(at(2026, 12, 7, 10, 7)).unwrap(),
            at(2026, 12, 7, 10, 15)
        );
        // 17:45 → next is 9:00 next day (hour 17 is included, minute 45 < 59? no:
        // 17:45 → 17:45 is past; next matching minute in hour 17 is none >= 46
        // divisible by 15 → none, so next day 09:00).
        assert_eq!(
            c.next_after(at(2026, 12, 7, 17, 45)).unwrap(),
            at(2026, 12, 8, 9, 0)
        );
        let c2 = parse("0,30 8 * * *").unwrap();
        assert_eq!(
            c2.next_after(at(2026, 12, 7, 8, 0)).unwrap(),
            at(2026, 12, 7, 8, 30)
        );
    }

    #[test]
    fn weekday_names_and_numbers() {
        // 2026-12-07 is a Monday. `0 9 * * 1` → next Monday 09:00.
        let c = parse("0 9 * * mon").unwrap();
        assert_eq!(
            c.next_after(at(2026, 12, 7, 10, 0)).unwrap(),
            at(2026, 12, 14, 9, 0)
        );
        let c7 = parse("0 9 * * 7").unwrap(); // 7 == Sunday
        assert_eq!(
            c7.next_after(at(2026, 12, 7, 10, 0)).unwrap(),
            at(2026, 12, 13, 9, 0)
        );
    }

    #[test]
    fn dom_dow_or_semantics() {
        // Both restricted: `0 0 13 * 5` fires on the 13th OR any Friday.
        let c = parse("0 0 13 * 5").unwrap();
        // 2026-12-07 (Mon) → next is Friday 2026-12-11.
        assert_eq!(
            c.next_after(at(2026, 12, 7, 0, 0)).unwrap(),
            at(2026, 12, 11, 0, 0)
        );
        // 2026-12-12 (Sat) → next is 2026-12-13 (the 13th, a Sunday).
        assert_eq!(
            c.next_after(at(2026, 12, 12, 0, 0)).unwrap(),
            at(2026, 12, 13, 0, 0)
        );
    }

    #[test]
    fn leap_day_only() {
        let c = parse("0 0 29 2 *").unwrap();
        // 2026 is not a leap year → next is 2028-02-29.
        assert_eq!(
            c.next_after(at(2026, 12, 7, 0, 0)).unwrap(),
            at(2028, 2, 29, 0, 0)
        );
        // Impossible date (Feb 31) → None within horizon.
        let bad = parse("0 0 31 2 *").unwrap();
        assert!(bad.next_after(at(2026, 1, 1, 0, 0)).is_none());
    }

    #[test]
    fn month_names() {
        let c = parse("0 0 1 jan *").unwrap();
        assert_eq!(
            c.next_after(at(2026, 12, 7, 0, 0)).unwrap(),
            at(2027, 1, 1, 0, 0)
        );
    }

    #[test]
    fn parse_errors() {
        assert_eq!(parse("* * * *").unwrap_err(), CronError::FieldCount);
        assert_eq!(parse("* * * * * *").unwrap_err(), CronError::FieldCount);
        assert!(matches!(parse("61 * * * *"), Err(CronError::OutOfRange(_))));
        assert!(matches!(parse("*/0 * * * *"), Err(CronError::BadField(_))));
        assert!(matches!(parse("5-2 * * * *"), Err(CronError::BadField(_))));
        assert!(matches!(
            parse("* * * * funday"),
            Err(CronError::BadField(_))
        ));
        assert_eq!(parse("  ").unwrap_err(), CronError::FieldCount);
    }
}
