//! One file per page. The shell draws the title and the server's buttons; the
//! page draws what is below.

use std::{rc::Rc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    Error,
    metrics::{Overview, Reading, Usage},
    model::JavaVendor,
    rights::Need,
};
use mcsm_ui::{
    BtnStyle, CurvePoint, InputState, Past, Pointing, button, tip,
    tokens::{StyledText as _, color, size, text},
};

use crate::{
    app::{AppModel, Page},
    messages::explain,
    shell::line,
};

/// What is done once a page has asked about its text that is not saved:
/// `true` if nothing is lost by leaving it now.
pub type Left = Box<dyn FnOnce(bool, &mut Window, &mut App)>;

pub mod add_server;
pub mod app_settings;
pub mod backup;
pub mod connection;
pub mod content;
pub mod files;
pub mod friends;
pub mod home;
pub mod memory;
pub mod overview;
pub mod people;
pub mod performance;
pub mod schedule;
pub mod settings;
mod update;

fn vendor_name(vendor: JavaVendor) -> &'static str {
    match vendor {
        JavaVendor::Mojang => "Mojang",
        JavaVendor::Adoptium => "Adoptium",
    }
}

/// What stands over a group of lines in a list.
pub(crate) fn group_head(id: &'static str, words: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .min_h(size::GROUP_HEAD)
        .pl(size::USER_ROW_PAD_X)
        .text(text::CAPTION)
        .text_color(color::DIM)
        .child(line(id, words.into()))
}

/// A path, shown the same way wherever it has one line: in the type of the
/// console, cut at its start where there is no room, so that the name at its
/// end stays, and whole under the mouse.
pub(crate) fn path_line(id: &'static str, path: impl Into<SharedString>) -> Div {
    let path: SharedString = path.into();
    let whole = path.clone();
    div().min_w_0().child(
        div()
            .id((id, 0usize))
            .text(text::CONSOLE)
            .text_color(color::DIM)
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_start()
            .tooltip(move |window, cx| tip(whole.clone(), window, cx))
            .child(line(id, path)),
    )
}

/// Nothing there yet: the words in the middle of their room and, where the page
/// has no button for it beside them, what to do next.
pub(crate) fn nothing_yet(
    id: &'static str,
    words: impl Into<SharedString>,
    steps: impl IntoIterator<Item = AnyElement>,
) -> Div {
    let steps: Vec<_> = steps.into_iter().collect();
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(size::DIALOG_PAD)
        .child(div().text(text::SERVER_NAME).child(line(id, words)))
        .when(!steps.is_empty(), |this| {
            this.child(div().flex().gap(size::CONTROL_GAP).children(steps))
        })
}

/// Nothing found: the words below what was searched with, and with them the way
/// out of the search while there is one.
pub(crate) fn nothing_found(
    id: &'static str,
    words: impl Into<SharedString>,
    clear: Option<Clear>,
) -> Div {
    div()
        .w_full()
        .py(size::FOUND_NONE_PAD_Y)
        .flex()
        .flex_col()
        .items_center()
        .gap(size::CONTROL_GAP)
        .child(div().text_color(color::DIM).child(line(id, words)))
        .when_some(clear, |this, clear| {
            this.child(
                button("found-none-clear", "검색어 지우기", BtnStyle::Secondary)
                    .on_click(move |_, window, cx| clear(window, cx)),
            )
        })
}

/// Takes the words of a search away.
pub(crate) type Clear = Rc<dyn Fn(&mut Window, &mut App)>;

/// Clears `input` as typing does, so that who filters hears of it, and leaves
/// the cursor in it. `None` while it holds nothing.
pub(crate) fn clearing(input: &Entity<InputState>, cx: &App) -> Option<Clear> {
    let input = input.clone();
    (!input.read(cx).value().is_empty()).then(|| {
        Rc::new(move |window: &mut Window, cx: &mut App| {
            input.update(cx, |input, cx| {
                input.clean(window, cx);
                input.focus(window, cx);
            });
        }) as Clear
    })
}

/// The particle after a number or a name, as it is read: "25가", "17이",
/// "'참나무 마을'이".
pub(crate) fn subject(word: impl ToString) -> &'static str {
    particle(&word.to_string(), ["이", "가", "이(가)"])
}

/// What something turns into or goes back to: "26.3으로", "26.4.1로".
pub(crate) fn toward(word: impl ToString) -> &'static str {
    let word = word.to_string();
    let last = word.chars().rev().find(|letter| letter.is_alphanumeric());
    // After ㄹ it is as after a vowel.
    match last.map(|letter| letter.to_ascii_lowercase()) {
        Some(letter @ '가'..='힣') if (letter as u32 - '가' as u32) % 28 == 8 => "로",
        Some('1' | '7' | '8' | 'l') => "로",
        _ => particle(&word, ["으로", "로", "(으)로"]),
    }
}

/// `subject` for what something is done to: "'참나무 마을'을".
pub(crate) fn object(word: impl ToString) -> &'static str {
    particle(&word.to_string(), ["을", "를", "을(를)"])
}

/// What stands between two that are named together: "마을과", "서버와".
pub(crate) fn with(word: impl ToString) -> &'static str {
    particle(&word.to_string(), ["과", "와", "과(와)"])
}

/// What something that is spoken of has after it: "마을은", "서버는".
pub(crate) fn topic(word: impl ToString) -> &'static str {
    particle(&word.to_string(), ["은", "는", "은(는)"])
}

/// The first of `forms` after a consonant, the second after a vowel, and the last
/// if it cannot be told. Quotes and other signs at the end are not read.
fn particle(word: &str, forms: [&'static str; 3]) -> &'static str {
    let [closed, open, either] = forms;
    let last = word.chars().rev().find(|letter| letter.is_alphanumeric());
    match last.map(|letter| letter.to_ascii_lowercase()) {
        // Each vowel has 28 endings, the first of which is none.
        Some(letter @ '가'..='힣') if (letter as u32 - '가' as u32) % 28 == 0 => open,
        Some('가'..='힣') => closed,
        Some('2' | '4' | '5' | '9') => open,
        Some('0'..='9') => closed,
        // Foreign words mostly get a vowel at the end, but not after these.
        Some('l'..='n') => closed,
        Some('a'..='z') => open,
        _ => either,
    }
}

/// The pages of one window.
pub struct Pages {
    overview: Entity<overview::OverviewPage>,
    performance: Entity<performance::PerformancePage>,
    people: Entity<people::PeoplePage>,
    files: Entity<files::FilesPage>,
    content: Entity<content::ContentPage>,
    settings: Entity<settings::SettingsPage>,
    backup: Entity<backup::BackupPage>,
    schedule: Entity<schedule::SchedulePage>,
    connection: Entity<connection::ConnectionPage>,
    friends: Entity<friends::FriendsPage>,
    add_server: Entity<add_server::AddServerPage>,
    app_settings: Entity<app_settings::AppSettingsPage>,
    home: Entity<home::HomePage>,
}

impl Pages {
    pub fn new(model: &Entity<AppModel>, window: &mut Window, cx: &mut App) -> Pages {
        Pages {
            overview: cx.new(|cx| overview::OverviewPage::new(model.clone(), window, cx)),
            performance: cx.new(|cx| performance::PerformancePage::new(model.clone(), window, cx)),
            people: cx.new(|cx| people::PeoplePage::new(model.clone(), window, cx)),
            files: cx.new(|cx| files::FilesPage::new(model.clone(), window, cx)),
            content: cx.new(|cx| content::ContentPage::new(model.clone(), window, cx)),
            settings: cx.new(|cx| settings::SettingsPage::new(model.clone(), window, cx)),
            backup: cx.new(|cx| backup::BackupPage::new(model.clone(), window, cx)),
            schedule: cx.new(|cx| schedule::SchedulePage::new(model.clone(), window, cx)),
            connection: cx.new(|cx| connection::ConnectionPage::new(model.clone(), window, cx)),
            friends: cx.new(|cx| friends::FriendsPage::new(model.clone(), window, cx)),
            add_server: cx.new(|cx| add_server::AddServerPage::new(model.clone(), window, cx)),
            app_settings: cx
                .new(|cx| app_settings::AppSettingsPage::new(model.clone(), window, cx)),
            home: cx.new(|cx| home::HomePage::new(model.clone(), window, cx)),
        }
    }

    /// Whether the page of contents has the worlds in front, a tab with no blue
    /// button of its own.
    pub(crate) fn on_worlds(&self, cx: &App) -> bool {
        self.content.read(cx).on_worlds(cx)
    }

    /// Whether the page of backups has a blue button of its own.
    pub(crate) fn backup_has_blue(&self, cx: &App) -> bool {
        self.backup.read(cx).has_blue(cx)
    }

    pub fn title(page: Page) -> &'static str {
        match page {
            Page::Overview => overview::TITLE,
            Page::Performance => performance::TITLE,
            Page::Users => people::TITLE,
            Page::Files => files::TITLE,
            Page::Content => content::TITLE,
            Page::Settings => settings::TITLE,
            Page::Backup => backup::TITLE,
            Page::Schedule => schedule::TITLE,
            Page::Connection => connection::TITLE,
            Page::Friends => friends::TITLE,
            Page::AddServer => add_server::TITLE,
            Page::AppSettings => app_settings::TITLE,
            Page::Home => home::TITLE,
        }
    }

    /// Asks a page that holds text that is not saved what is to become of it.
    pub fn ask_to_leave(&self, page: Page, left: Left, window: &mut Window, cx: &mut App) {
        match page {
            Page::Files => self.files.update(cx, |page, cx| {
                page.ask_to_leave(left, window, cx);
            }),
            Page::Settings => self.settings.update(cx, |page, cx| {
                page.ask_to_leave(left, window, cx);
            }),
            // No other page holds any.
            _ => left(true, window, cx),
        }
    }

    pub fn view(&self, page: Page) -> AnyElement {
        match page {
            Page::Overview => self.overview.clone().into_any_element(),
            Page::Performance => self.performance.clone().into_any_element(),
            Page::Users => self.people.clone().into_any_element(),
            Page::Files => self.files.clone().into_any_element(),
            Page::Content => self.content.clone().into_any_element(),
            Page::Settings => self.settings.clone().into_any_element(),
            Page::Backup => self.backup.clone().into_any_element(),
            Page::Schedule => self.schedule.clone().into_any_element(),
            Page::Connection => self.connection.clone().into_any_element(),
            Page::Friends => self.friends.clone().into_any_element(),
            Page::AddServer => self.add_server.clone().into_any_element(),
            Page::AppSettings => self.app_settings.clone().into_any_element(),
            Page::Home => self.home.clone().into_any_element(),
        }
    }
}

/// Of a folder that servers cannot be made in.
pub(crate) const OWN_FOLDER: &str =
    "구동기가 쓰는 폴더라 서버를 둘 수 없습니다. 다른 폴더를 고르세요";

/// What a folder for new servers says that cannot be written to: nothing where
/// it takes rights, which are asked for at the press; why where it is never
/// given; else `locked`.
pub(crate) fn said_of_locked(rights: Need, locked: &str) -> Option<SharedString> {
    match rights {
        Need::Rights => None,
        Need::Never(why) => {
            let why = explain(&Error::NoRights(why));
            Some(format!("{} {}", why.what, why.fix).into())
        }
        Need::Nothing => Some(locked.to_string().into()),
    }
}

/// The readings of a server as a curve of the last `span` shows them, of each what
/// `value` tells. The points are those of the history, at the same places.
pub(crate) fn past(
    overview: &Overview,
    span: Duration,
    value: impl Fn(Usage) -> Option<f32>,
) -> Past {
    let point = |of: &Reading| CurvePoint {
        at: of.at.as_secs_f64(),
        value: value(of.usage),
        after_gap: of.after_gap,
    };
    let now = overview.history_now;
    // Until the next reading comes the last one stands.
    let last = overview.history.last();
    let held = last.filter(|last| overview.history_holds && last.at < now);
    let held = held.map(|last| Reading {
        at: now,
        after_gap: false,
        ..*last
    });
    let points = overview.history.iter().chain(&held).map(point);
    Past::new(now.as_secs_f64(), span.as_secs_f64(), points)
}

/// When something was that is pointed at, or `None` if that is now.
pub(crate) fn ago(at: Pointing) -> Option<String> {
    let seconds = at.ago.round() as u32;
    (seconds > 0).then(|| time_ago(seconds))
}

/// What is read of what a curve points at: `now` until it does, and then what
/// `value` tells of the reading there.
pub(crate) fn say_pointed(
    at: Option<Pointing>,
    now: &str,
    value: impl Fn(usize) -> Option<String>,
) -> SharedString {
    match at.and_then(|at| Some((at, ago(at)?))) {
        None => format!("지금, {now}").into(),
        Some((at, ago)) => {
            let value = at.point.and_then(value);
            format!("{ago}, {}", value.as_deref().unwrap_or("값 없음")).into()
        }
    }
}

/// How long ago `seconds` was, as the curves say it: "40초 전", "3분 전",
/// "3분 10초 전".
pub(crate) fn time_ago(seconds: u32) -> String {
    match (seconds / 60, seconds % 60) {
        (0, seconds) => format!("{seconds}초 전"),
        (minutes, 0) => format!("{minutes}분 전"),
        (minutes, seconds) => format!("{minutes}분 {seconds}초 전"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_ago_reads_seconds_and_minutes() {
        for (seconds, expected) in [
            (10, "10초 전"),
            (50, "50초 전"),
            (60, "1분 전"),
            (70, "1분 10초 전"),
            (590, "9분 50초 전"),
        ] {
            assert_eq!(time_ago(seconds), expected);
        }
    }

    #[test]
    fn particles_fit_the_last_letter() {
        for (word, expected) in [
            ("확인 서버", "를"),
            ("참나무 마을", "을"),
            ("'참나무 마을'", "을"),
            ("서버 2", "를"),
            ("서버 (3)", "을"),
            ("Server", "를"),
            ("SURVIVAL", "을"),
            ("世界", "을(를)"),
            ("!", "을(를)"),
        ] {
            assert_eq!(object(word), expected, "{word}");
        }
        for (number, expected) in [(8, "이"), (17, "이"), (21, "이"), (25, "가"), (10, "이")] {
            assert_eq!(subject(number), expected, "{number}");
        }
        assert_eq!(subject("건축 서버"), "가");
        for (word, expected) in [
            ("26.3", "으로"),
            ("26.4", "로"),
            ("26.4.1", "로"),
            ("1.20.6", "으로"),
            ("1.21.8", "로"),
            ("26.10", "으로"),
            ("24w14a", "로"),
            ("Paper 마을", "로"),
            ("Paper", "로"),
        ] {
            assert_eq!(toward(word), expected, "{word}");
        }
    }
}
