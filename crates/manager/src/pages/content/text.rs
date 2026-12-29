//! The words of the page of contents: what a line says of one thing, what is
//! asked before something is done, and what is said when it is.

use std::time::SystemTime;

use mcsm_core::{
    content::{From, Item, Kind, Tab, Waiting, choose::Choice},
    schedule::{Clock as _, WindowsClock},
};

use crate::pages::{object, topic, toward, with};

/// What a kind is called.
pub(super) fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Mod => "모드",
        Kind::Plugin => "플러그인",
        Kind::DataPack => "데이터팩",
    }
}

pub(super) fn tab_name(tab: Tab) -> &'static str {
    kind_of_tab(tab).map_or("월드", kind_name)
}

/// The kind that a tab lists. The worlds are none.
pub(super) fn kind_of_tab(tab: Tab) -> Option<Kind> {
    match tab {
        Tab::Mods => Some(Kind::Mod),
        Tab::Plugins => Some(Kind::Plugin),
        Tab::DataPacks => Some(Kind::DataPack),
        Tab::Worlds => None,
    }
}

pub(super) fn tab_of(kind: Kind) -> Tab {
    match kind {
        Kind::Mod => Tab::Mods,
        Kind::Plugin => Tab::Plugins,
        Kind::DataPack => Tab::DataPacks,
    }
}

/// What is said once these worlds were put in, each by its name.
pub(super) fn worlds_put(names: &[String]) -> String {
    match names {
        [name] => format!("'{name}' 월드를 넣었습니다"),
        many => format!("월드 {}개를 넣었습니다", many.len()),
    }
}

/// The line below a name: `new` is the part in the color of a name.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Subtitle {
    pub before: String,
    pub new: String,
    pub after: String,
    /// The whole of it says that something may not work.
    pub warns: bool,
}

impl Subtitle {
    fn plain(text: String) -> Subtitle {
        Subtitle {
            before: text,
            ..Subtitle::default()
        }
    }

    pub(super) fn whole(&self) -> String {
        format!("{}{}{}", self.before, self.new, self.after)
    }
}

/// What is said below the name of `item`. `receiving`: its update is being
/// fetched.
pub(super) fn subtitle(item: &Item, receiving: bool) -> Subtitle {
    let version = item.version.as_deref();
    // The version it has, what turns into what, and what is said of that.
    let turns = |new: &str, after: &str| Subtitle {
        before: version.map_or_else(String::new, |version| format!("{version} → ")),
        new: new.to_string(),
        after: after.to_string(),
        warns: false,
    };
    let then = |said: &str| {
        let version = version.map_or_else(String::new, |version| format!("{version}, "));
        Subtitle::plain(format!("{version}{said}"))
    };
    match &item.waiting {
        Some(Waiting::Becomes { number, .. }) => return turns(number, ", 다음에 켤 때 바뀜"),
        Some(Waiting::On) => return then("다음에 켤 때 켜짐"),
        Some(Waiting::Off) => return then("다음에 켤 때 꺼짐"),
        Some(Waiting::Out) => return then("다음에 켤 때 빠짐"),
        None => {}
    }
    let newer = item.newer.as_ref();
    if let (true, Some(newer)) = (receiving, newer) {
        return turns(&newer.number, ", 받는 중");
    }
    if !item.fits {
        let made = item.made_for.as_ref();
        let made = made.map_or_else(String::new, |game| format!("{game}용이라 "));
        return Subtitle {
            warns: true,
            ..Subtitle::plain(format!("{made}켜지지 않을 수 있습니다"))
        };
    }
    if let Some(newer) = newer {
        return turns(&newer.number, if newer.beta { " 베타" } else { "" });
    }
    let beta = if item.beta { " 베타" } else { "" };
    let version = version.map(|version| format!("{version}{beta}"));
    Subtitle::plain(match (&item.from, version) {
        (From::Own, Some(version)) => format!("{version}, 직접 넣음"),
        (From::Own, None) => "직접 넣음".to_string(),
        (From::Modrinth { .. }, version) => version.unwrap_or_default(),
    })
}

/// Where Modrinth shows the project of this slug. A slug is told by a server on
/// the internet, so only one that can be nothing but a name leads anywhere.
pub(super) fn page_at(kind: Kind, slug: &str) -> Option<String> {
    let plain = |letter: char| letter.is_ascii_alphanumeric() || "-_".contains(letter);
    let kind = match kind {
        Kind::Mod => "mod",
        Kind::Plugin => "plugin",
        Kind::DataPack => "datapack",
    };
    (!slug.is_empty() && slug.chars().all(plain))
        .then(|| format!("https://modrinth.com/{kind}/{slug}"))
}

/// Why it is asked before this is turned off or taken out. Nothing if it need
/// not be.
pub(super) fn reasons(item: &Item) -> Vec<String> {
    let needed = (!item.needed_by.is_empty())
        .then(|| format!("{}에 필요합니다.", item.needed_by.join(", ")));
    // What is off has made none of the world yet.
    let terrain =
        (item.makes_terrain && item.on).then(|| "월드가 이어지지 않을 수 있습니다.".to_string());
    needed.into_iter().chain(terrain).collect()
}

/// What is to be known before what was chosen is put in: what does not go
/// together, and what there is nothing of. Nothing if it can just be done.
pub(super) fn before_putting(choice: &Choice) -> Vec<String> {
    let mut lines: Vec<String> = choice
        .clashes
        .iter()
        .map(|clash| {
            let (new, has) = (&clash.new, &clash.has);
            format!(
                "{new}{} {has}{} 함께 쓸 수 없습니다.",
                with(new),
                topic(has)
            )
        })
        .collect();
    if !choice.missing.is_empty() {
        // One whose title is not known can only be counted.
        let first = choice.missing.iter().find(|title| !title.is_empty());
        let count = choice.missing.len();
        let which = match first {
            Some(title) if count == 1 => title.clone(),
            Some(title) => format!("{title} 외 {}개", count - 1),
            None => format!("{count}개"),
        };
        lines.push(format!("이 서버에 맞는 것이 없습니다: {which}"));
    }
    lines
}

/// What is said once these were updated, each by its name and new number, and
/// `along` what had to come with them.
pub(super) fn updated(updated: &[(String, String)], along: &[String]) -> String {
    let what = match updated {
        [(name, number)] => format!("{name} {number}{}", toward(number)),
        many => format!("{}개를", many.len()),
    };
    match along {
        [] => format!("{what} 업데이트했습니다"),
        along => format!(
            "{what} 업데이트하고 함께 필요한 {}도 넣었습니다",
            once(along)
        ),
    }
}

/// The titles, each named once: one project can come as two kinds.
fn once(titles: &[String]) -> String {
    let mut named: Vec<&str> = Vec::new();
    for title in titles {
        if !named.contains(&title.as_str()) {
            named.push(title);
        }
    }
    named.join(", ")
}

/// What is said once `name` was taken out, or is to be at the next start.
pub(super) fn taken_out(name: &str, at_next_start: bool) -> String {
    let what = format!("{name}{}", object(name));
    match at_next_start {
        true => format!("{what} 다음에 켤 때 뺍니다"),
        false => format!("{what} 휴지통으로 보냈습니다"),
    }
}

/// How many, as a count of downloads is said: "1,240만".
pub(super) fn amount(count: u64) -> String {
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
pub(super) fn grouped(number: u64) -> String {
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
pub(super) fn since(at: SystemTime, now: SystemTime) -> String {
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

/// The day of `at`, with its year if that is not the one of `now`.
pub(super) fn on_day(at: SystemTime, now: SystemTime) -> String {
    let (at, now) = (WindowsClock.local(at), WindowsClock.local(now));
    let day = format!("{}월 {}일", at.month, at.day);
    match at.year == now.year {
        true => day,
        false => format!("{}년 {day}", at.year),
    }
}

/// What is said once these were put in, by hand or found, and `along` what
/// had to come with what was found.
pub(super) fn added(names: &[String], along: &[String]) -> String {
    match (names, along) {
        ([name], []) => format!("{name}{} 넣었습니다", object(name)),
        ([name], along) => format!(
            "{name}{} 함께 필요한 {}도 넣었습니다",
            with(name),
            once(along)
        ),
        (many, _) => format!("{}개를 넣었습니다", many.len()),
    }
}

/// What is said once `name` is of the version `number`.
pub(super) fn changed(name: &str, number: &str) -> String {
    format!("{name} {number}{} 바꿨습니다", toward(number))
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

    #[test]
    fn a_day_is_said_with_its_year_only_if_it_is_another() {
        // Noon of 2026-12-24 and of 2025-12-24.
        let at = UNIX_EPOCH + Duration::from_secs(1_798_113_600);
        let earlier = UNIX_EPOCH + Duration::from_secs(1_766_577_600);
        let now = UNIX_EPOCH + Duration::from_secs(1_798_459_200);
        assert_eq!(on_day(at, now), "12월 24일");
        assert_eq!(on_day(earlier, now), "2025년 12월 24일");
    }

    #[test]
    fn what_came_along_twice_is_named_once() {
        let along = ["Vault".to_string(), "Vault".to_string()];
        assert_eq!(
            added(&["BlueMap".to_string()], &along),
            "BlueMap와 함께 필요한 Vault도 넣었습니다"
        );
        assert_eq!(added(&["Chunky".to_string()], &[]), "Chunky를 넣었습니다");
        assert_eq!(
            updated(&[("Vault".into(), "2".into())], &along),
            "Vault 2로 업데이트하고 함께 필요한 Vault도 넣었습니다"
        );
    }

    #[test]
    fn only_a_plain_slug_leads_to_a_page() {
        assert_eq!(
            page_at(Kind::DataPack, "terralith").as_deref(),
            Some("https://modrinth.com/datapack/terralith")
        );
        assert_eq!(
            page_at(Kind::Plugin, "a_B-2").as_deref(),
            Some("https://modrinth.com/plugin/a_B-2")
        );
        for slug in ["", "..", "a/b", "a?b", "a#b", "a b", "a%2e", "한글"] {
            assert_eq!(page_at(Kind::Mod, slug), None, "{slug}");
        }
    }
}
