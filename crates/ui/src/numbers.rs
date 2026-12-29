//! Numbers and times as they are said.

use std::time::SystemTime;

/// How many, as a count of downloads is said: "1,240만".
pub fn amount(count: u64) -> String {
    let (hundred_millions, rest) = (count / 100_000_000, count % 100_000_000 / 10_000);
    match (hundred_millions, rest) {
        (0, 0) => grouped(count),
        (0, ten_thousands) => format!("{}만", grouped(ten_thousands)),
        (hundred_millions, 0) => format!("{}억", grouped(hundred_millions)),
        (hundred_millions, rest) => {
            format!("{}억 {}만", grouped(hundred_millions), grouped(rest))
        }
    }
}

/// With a comma before every third digit from the end.
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut said = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at) % 3 == 0 {
            said.push(',');
        }
        said.push(digit);
    }
    said
}

/// How long ago `at` was: "3일 전".
pub fn since(at: SystemTime, now: SystemTime) -> String {
    let ago = now.duration_since(at).unwrap_or_default();
    match ago.as_secs() / (24 * 60 * 60) {
        0 => "오늘".to_string(),
        1 => "어제".to_string(),
        days @ 2..7 => format!("{days}일 전"),
        days @ 7..30 => format!("{}주 전", days / 7),
        days @ 30..365 => format!("{}개월 전", (days / 30).min(12)),
        days => format!("{}년 전", days / 365),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn days_ago(days: u64) -> String {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        since(now - Duration::from_secs(days * 24 * 60 * 60), now)
    }

    #[test]
    fn many_are_counted_in_ten_thousands() {
        for (count, expected) in [
            (0, "0"),
            (999, "999"),
            (1_240, "1,240"),
            (9_999, "9,999"),
            (10_000, "1만"),
            (4_100_000, "410만"),
            (12_400_000, "1,240만"),
            (100_000_000, "1억"),
            (150_004_000, "1억 5,000만"),
        ] {
            assert_eq!(amount(count), expected);
        }
    }

    #[test]
    fn how_long_ago_is_said_in_the_largest_unit() {
        for (days, expected) in [
            (0, "오늘"),
            (1, "어제"),
            (3, "3일 전"),
            (6, "6일 전"),
            (7, "1주 전"),
            (20, "2주 전"),
            (30, "1개월 전"),
            (70, "2개월 전"),
            (364, "12개월 전"),
            (365, "1년 전"),
        ] {
            assert_eq!(days_ago(days), expected);
        }
        // A clock that is behind.
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert_eq!(since(now + Duration::from_secs(60), now), "오늘");
    }
}
