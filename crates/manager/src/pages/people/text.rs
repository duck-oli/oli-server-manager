//! The words of the page of players.

use std::time::{Duration, SystemTime};

use gpui_kit::Rgba;
use mcsm_core::{
    people::{
        Person,
        lists::{Ban, IpBan, List},
    },
    schedule::{Clock as _, WindowsClock},
};
use mcsm_ui::tokens::color;

use crate::app::Doing;

/// The day of `at`: "오늘", "어제", "12월 20일", and with the year in another one.
fn day(at: SystemTime, now: SystemTime) -> String {
    let date = |at| {
        let at = WindowsClock.local(at);
        (at.year, at.month, at.day)
    };
    let (year, month, of_month) = date(at);
    let yesterday = now.checked_sub(Duration::from_secs(24 * 3600));
    if date(at) == date(now) {
        "오늘".to_string()
    } else if yesterday.is_some_and(|yesterday| date(at) == date(yesterday)) {
        "어제".to_string()
    } else if year == date(now).0 {
        format!("{month}월 {of_month}일")
    } else {
        format!("{year}년 {month}월 {of_month}일")
    }
}

pub(crate) fn doing(doing: Doing) -> &'static str {
    match doing {
        Doing::Changing => "바꾸는 중입니다",
        Doing::SendingAway => "내보내는 중입니다",
    }
}

/// How short ago is said to be just now.
const JUST_NOW: Duration = Duration::from_secs(10 * 60);

/// When one came who is not on the whitelist: "방금", then the day.
pub(super) fn came_at(at: SystemTime, now: SystemTime) -> String {
    match now.duration_since(at).unwrap_or_default() < JUST_NOW {
        true => "방금".to_string(),
        false => day(at, now),
    }
}

/// When a player was there.
pub(super) fn when_there(person: &Person, now: SystemTime) -> String {
    match (person.online, person.last) {
        (true, _) => "접속 중".to_string(),
        (false, Some(last)) => format!("마지막 접속 {}", day(last, now)),
        (false, None) => "아직 접속한 적 없음".to_string(),
    }
}

/// Why and when someone was banned.
fn why_banned(reason: Option<&str>, at: Option<SystemTime>, now: SystemTime) -> String {
    let reason = reason.unwrap_or("이유 없음");
    match at {
        Some(at) => format!("{reason}, {}", day(at, now)),
        None => reason.to_string(),
    }
}

pub(super) fn ban(ban: &Ban, now: SystemTime) -> String {
    why_banned(ban.reason.as_deref(), ban.created_at(), now)
}

pub(super) fn ip_ban(ban: &IpBan, now: SystemTime) -> String {
    why_banned(ban.reason.as_deref(), ban.created_at(), now)
}

/// That the file of a list cannot be read.
pub(crate) fn unreadable(list: List) -> String {
    let file = list.file();
    format!("{file}{} 읽을 수 없습니다", crate::pages::object(file))
}

/// The color of a player's face, the same for the same name whoever else there
/// is.
pub(crate) fn tile(name: &str) -> Rgba {
    let sum = name.bytes().fold(0usize, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(byte.into())
    });
    color::SERVER_TILES[sum % color::SERVER_TILES.len()]
}
