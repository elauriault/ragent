use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SECONDS_PER_DAY: u64 = 86_400;
// 1 January 1970 was a Thursday.
const WEEKDAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];

/// The current date and time in UTC, because the standard library does not know the time zone.
pub fn now() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc(since_epoch)
}

fn format_utc(since_epoch: Duration) -> String {
    let seconds = since_epoch.as_secs();
    let days = seconds / SECONDS_PER_DAY;
    let weekday = WEEKDAYS[(days % 7) as usize];
    let (year, month, day) = date(days);
    let hour = seconds % SECONDS_PER_DAY / 3600;
    let minute = seconds % 3600 / 60;
    format!("{weekday} {year}-{month:02}-{day:02} at {hour:02}:{minute:02} UTC")
}

fn date(days_since_epoch: u64) -> (u64, u64, u64) {
    let mut days = days_since_epoch;
    let mut year = 1970;
    while days >= days_in_year(year) {
        days -= days_in_year(year);
        year += 1;
    }
    let mut month = 1;
    while days >= days_in_month(year, month) {
        days -= days_in_month(year, month);
        month += 1;
    }
    (year, month, days + 1)
}

fn is_leap(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_year(year: u64) -> u64 {
    if is_leap(year) { 366 } else { 365 }
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates_around_year_ends_and_leap_days() {
        for (seconds, expected) in [
            (0, "Thursday 1970-01-01 at 00:00 UTC"),
            (951_782_399, "Monday 2000-02-28 at 23:59 UTC"),
            (951_782_400, "Tuesday 2000-02-29 at 00:00 UTC"),
            (1_798_761_599, "Thursday 2026-12-31 at 23:59 UTC"),
            (1_798_761_600, "Friday 2027-01-01 at 00:00 UTC"),
            (4_107_542_400, "Monday 2100-03-01 at 00:00 UTC"),
        ] {
            assert_eq!(format_utc(Duration::from_secs(seconds)), expected);
        }
    }
}
