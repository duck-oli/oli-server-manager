//! The first card of the app's settings: which version this is, whether there is
//! a newer one, and how it is getting on.

use gpui_kit::{
    AnyElement, App, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::update::{Feed, Version};
use mcsm_ui::{
    BtnStyle,
    bar::format_size,
    button, controls, progress_bar,
    tokens::{StyledText as _, color, size, text},
};

use crate::{
    app::{AppModel, Update},
    messages::Notice,
    pages::{object, subject},
    shell::line,
    update::Origin,
};

const KEPT: &str = "서버를 끄지 않습니다. 켜져 있으면 모두 꺼진 뒤에 바꿉니다";

/// What the card says, and what can be pressed there.
pub(super) fn body(model: &Entity<AppModel>, cx: &App) -> Div {
    let of = model.read(cx);
    let own = Version::own();
    let mut head = format!("버전 {own}");
    let mut said: Option<(String, bool)> = None;
    let mut bar: Option<AnyElement> = None;
    let mut buttons: Vec<controls::Btn> = Vec::new();
    let failed = |notice: &Notice| Some((format!("{} {}", notice.what, notice.fix), true));

    let look = || {
        let model = model.clone();
        button("look-for-update", "지금 확인", BtnStyle::Secondary).on_click(move |_, _, cx| {
            model.update(cx, |model, cx| model.look_for_update(true, cx));
        })
    };
    let take = |label: &'static str| {
        let model = model.clone();
        button("take-update", label, BtnStyle::Primary).on_click(move |_, _, cx| {
            model.update(cx, |model, cx| model.take_update(cx));
        })
    };
    let cancel = || {
        let model = model.clone();
        button("drop-update", "취소", BtnStyle::Secondary)
            .name("업데이트 취소")
            .on_click(move |_, _, cx| {
                model.update(cx, |model, cx| model.drop_update(cx));
            })
    };

    match of.update_state() {
        Update::Unknown => {
            if matches!(of.origin(), Origin::Updated(_)) {
                said = Some(("새 버전으로 바꿨습니다".into(), false));
            }
            buttons.push(look());
        }
        Update::Looking => {
            said = Some(("새 버전이 있는지 확인하는 중".into(), false));
            buttons.push(look().disabled(true));
        }
        Update::Newest => {
            said = Some((
                if matches!(of.origin(), Origin::Updated(_)) {
                    "새 버전으로 바꿨습니다. 가장 새 버전입니다".into()
                } else {
                    "가장 새 버전입니다".into()
                },
                false,
            ));
            buttons.push(look());
        }
        Update::NotFound(notice) => {
            said = failed(notice);
            buttons.push(look());
        }
        Update::There(release) => {
            let version = release.version;
            head = format!("새 버전 {version}{} 나왔습니다", subject(version));
            said = Some((
                format!(
                    "지금 버전 {own}. 크기 {}. {KEPT}",
                    format_size(release.size)
                ),
                false,
            ));
            let page = Feed::official().page(release);
            buttons.push(
                button("update-page", "바뀐 점 보기", BtnStyle::Secondary)
                    .on_click(move |_, _, cx| cx.open_url(&page)),
            );
            buttons.push(take("업데이트"));
        }
        Update::Fetching(release, done) => {
            head = format!("새 버전 {} 받는 중", release.version);
            let amounts = format!("{} / {}", format_size(*done), format_size(release.size));
            let part = *done as f32 / release.size.max(1) as f32;
            bar = Some(
                progress_bar(part, format!("새 버전 받는 중 {amounts}").into())
                    .id("update-bar")
                    .into_any_element(),
            );
            said = Some((amounts, false));
            buttons.push(cancel());
        }
        Update::Waiting(release) => {
            let version = release.version;
            head = format!("새 버전 {version}{} 받았습니다", object(version));
            let holds = of.holds_update(cx).unwrap_or("곧 구동기를 다시 켭니다");
            said = Some((holds.to_string(), false));
            buttons.push(cancel());
        }
        Update::Failed(release, notice) => {
            let version = release.version;
            head = format!("새 버전 {version}{} 받지 못했습니다", object(version));
            said = failed(notice);
            buttons.push(take("다시 해보기"));
        }
    }

    div()
        .flex()
        .items_center()
        .gap(size::CONTROL_GAP)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(size::FORM_GAP)
                .child(line("version", head))
                .children(bar)
                .when_some(said, |this, (said, bad)| {
                    this.child(
                        div()
                            .text(text::CAPTION)
                            .text_color(if bad { color::FAIL } else { color::DIM })
                            .child(live_line("update-said", said)),
                    )
                }),
        )
        .children(buttons)
}

/// A line that wraps, since it may hold what went wrong and what to do.
fn live_line(id: &'static str, said: String) -> impl IntoElement {
    let said = SharedString::from(said);
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(said.clone())
        .child(said)
}
