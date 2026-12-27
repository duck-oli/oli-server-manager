//! Formatting and parsing of schedule times, wait durations, last results,
//! and live running states.

use std::time::SystemTime;

use mcsm_core::{
    plans::{LastRun, Power, RunResult, Schedule, Step, TimeOfDay, When},
    schedule::{Clock as _, Local, Running, WindowsClock},
};

use crate::messages::explain_run_failure;

pub(super) const WEEKDAYS: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];
const MAX_WAIT_SECONDS: u32 = 2 * 60 * 60;

pub(super) fn power_label(action: Power) -> &'static str {
    match action {
        Power::Start => "켜기",
        Power::Stop => "끄기",
        Power::Restart => "다시 시작",
    }
}

pub(super) fn format_when(when: &When) -> String {
    match *when {
        When::Every { minutes } if minutes < 60 => format!("{minutes}분마다"),
        When::Every { minutes } => format!("{}시간마다", minutes / 60),
        When::Daily { at } => format!("매일 {}", format_clock(at)),
        When::Weekly { days, at } => {
            let names: Vec<&str> = WEEKDAYS
                .iter()
                .enumerate()
                .filter_map(|(ix, day)| (days.0 & (1 << ix) != 0).then_some(*day))
                .collect();
            format!("매주 {} {}", names.join(", "), format_clock(at))
        }
        When::Monthly { day, at } => format!("매월 {day}일 {}", format_clock(at)),
    }
}

pub(super) fn format_clock(at: TimeOfDay) -> String {
    format!("{:02}:{:02}", at.hour, at.minute)
}

/// Parses `H:MM` or `HH:MM` within 00:00..=23:59.
pub(super) fn parse_clock(text: &str) -> Option<TimeOfDay> {
    let (h, m) = text.split_once(':')?;
    if !(1..=2).contains(&h.len())
        || m.len() != 2
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hour: u8 = h.parse().ok()?;
    let minute: u8 = m.parse().ok()?;
    (hour <= 23 && minute <= 59).then_some(TimeOfDay { hour, minute })
}

/// Parses a custom wait duration in `1..=7200` seconds (e.g. `"90"`, `"90초"`, `"5분"`, `"1시간 30분"`).
pub(super) fn parse_wait(input: &str) -> Option<u32> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        let secs: u32 = s.parse().ok()?;
        return (1..=MAX_WAIT_SECONDS).contains(&secs).then_some(secs);
    }
    let mut rest = s;
    let mut total: u32 = 0;
    let mut seen_h = false;
    let mut seen_m = false;
    let mut seen_s = false;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let value: u32 = rest[..digits_len].parse().ok()?;
        rest = rest[digits_len..].trim_start();
        let unit = if let Some(after) = rest.strip_prefix("시간") {
            if seen_h {
                return None;
            }
            seen_h = true;
            rest = after;
            3600u32
        } else if let Some(after) = rest.strip_prefix('분') {
            if seen_m {
                return None;
            }
            seen_m = true;
            rest = after;
            60u32
        } else {
            let after = rest.strip_prefix('초')?;
            if seen_s {
                return None;
            }
            seen_s = true;
            rest = after;
            1u32
        };
        total = total.checked_add(value.checked_mul(unit)?)?;
        rest = rest.trim_start();
    }
    (1..=MAX_WAIT_SECONDS).contains(&total).then_some(total)
}

pub(super) fn format_wait(seconds: u32) -> String {
    if seconds < 60 {
        format!("{seconds}초")
    } else if seconds.is_multiple_of(3600) {
        format!("{}시간", seconds / 3600)
    } else if seconds < 3600 && seconds.is_multiple_of(60) {
        format!("{}분", seconds / 60)
    } else if seconds >= 3600 {
        let h = seconds / 3600;
        let m = (seconds % 3600) / 60;
        let s = seconds % 60;
        if s == 0 {
            format!("{h}시간 {m}분")
        } else {
            format!("{h}시간 {m}분 {s}초")
        }
    } else {
        format!("{}분 {}초", seconds / 60, seconds % 60)
    }
}

pub(super) fn format_running(schedule: &Schedule, run: &Running, now: SystemTime) -> String {
    match schedule.steps.get(run.step) {
        Some(Step::Wait { .. }) => match run.until {
            Some(until) => {
                let left = until.duration_since(now).unwrap_or_default().as_secs();
                if left >= 3600 {
                    format!(
                        "기다리는 중 {}:{:02}:{:02}",
                        left / 3600,
                        (left % 3600) / 60,
                        left % 60
                    )
                } else {
                    format!("기다리는 중 {}:{:02}", left / 60, left % 60)
                }
            }
            None => "기다리는 중".to_string(),
        },
        Some(Step::Power {
            action: Power::Start,
        }) => "켜는 중".to_string(),
        Some(Step::Power {
            action: Power::Stop,
        }) => "끄는 중".to_string(),
        Some(Step::Power {
            action: Power::Restart,
        }) => "다시 시작하는 중".to_string(),
        Some(Step::Backup) => "백업하는 중".to_string(),
        Some(Step::Say { .. }) => "메시지 보내는 중".to_string(),
        Some(Step::Command { .. }) => "명령어 보내는 중".to_string(),
        None => "실행 중".to_string(),
    }
}

pub(super) fn format_last(last: &LastRun, now: SystemTime) -> String {
    let when = format_relative_time(last.at, now);
    match &last.result {
        RunResult::Done => format!("{when} 완료"),
        RunResult::SkippedOff => format!("{when} 건너뜀, 서버가 꺼져 있음"),
        RunResult::SkippedNobody => format!("{when} 건너뜀, 접속한 사람 없음"),
        RunResult::Missed => format!("{when} 늦어서 하지 않음"),
        RunResult::Stopped => format!("{when} 멈춤"),
        RunResult::Failed { kind, .. } => {
            format!("{when} 실패, {}", explain_run_failure(kind))
        }
    }
}

pub(super) fn format_relative_time(at: SystemTime, now: SystemTime) -> String {
    let at = WindowsClock.local(at);
    let now = WindowsClock.local(now);
    let diff = day_number(&at) - day_number(&now);
    let clock = format!("{:02}:{:02}", at.hour, at.minute);
    match diff {
        0 => format!("오늘 {clock}"),
        1 => format!("내일 {clock}"),
        -1 => format!("어제 {clock}"),
        -6..=-2 | 2..=6 => format!("{}요일 {clock}", WEEKDAYS[usize::from(at.weekday) % 7]),
        _ if at.year == now.year => format!("{}월 {}일 {clock}", at.month, at.day),
        _ => format!("{}년 {}월 {}일 {clock}", at.year, at.month, at.day),
    }
}

/// Days since 1970-01-01 for a local calendar date.
fn day_number(local: &Local) -> i64 {
    let month = i64::from(local.month);
    let year = i64::from(local.year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + i64::from(local.day) - 1;
    let of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + of_year;
    era * 146_097 + of_era - 719_468
}

#[cfg(test)]
mod tests {
    use mcsm_core::plans::Days;

    use super::*;

    #[test]
    fn when_and_wait_are_formatted_as_in_the_mockup() {
        assert_eq!(format_when(&When::Every { minutes: 15 }), "15분마다");
        assert_eq!(format_when(&When::Every { minutes: 180 }), "3시간마다");
        assert_eq!(
            format_when(&When::Daily {
                at: TimeOfDay { hour: 6, minute: 0 }
            }),
            "매일 06:00"
        );
        assert_eq!(
            format_when(&When::Weekly {
                days: Days((1 << 4) | (1 << 5)),
                at: TimeOfDay {
                    hour: 19,
                    minute: 0
                }
            }),
            "매주 금, 토 19:00"
        );
        assert_eq!(
            format_when(&When::Monthly {
                day: 1,
                at: TimeOfDay { hour: 4, minute: 0 }
            }),
            "매월 1일 04:00"
        );
        assert_eq!(format_wait(5), "5초");
        assert_eq!(format_wait(60), "1분");
        assert_eq!(format_wait(300), "5분");
        assert_eq!(format_wait(3600), "1시간");
        assert_eq!(format_wait(90), "1분 30초");
    }

    #[test]
    fn clock_and_custom_wait_inputs_are_checked() {
        assert_eq!(parse_clock("06:00"), Some(TimeOfDay { hour: 6, minute: 0 }));
        assert_eq!(
            parse_clock("23:59"),
            Some(TimeOfDay {
                hour: 23,
                minute: 59
            })
        );
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("25:00"), None);
        assert_eq!(parse_clock("12:60"), None);
        assert_eq!(parse_clock("12:5"), None);

        assert_eq!(parse_wait("1"), Some(1));
        assert_eq!(parse_wait("90초"), Some(90));
        assert_eq!(parse_wait("5분"), Some(300));
        assert_eq!(parse_wait("1시간 30분"), Some(5400));
        assert_eq!(parse_wait("2시간"), Some(7200));
        assert_eq!(parse_wait("0"), None);
        assert_eq!(parse_wait("0초"), None);
        assert_eq!(parse_wait("7201"), None);
        assert_eq!(parse_wait("3시간"), None);
        assert_eq!(parse_wait("abc"), None);
    }
}
