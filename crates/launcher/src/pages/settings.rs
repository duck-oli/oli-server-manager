//! The settings of the launcher: the account and the version.

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement as _, Styled as _, div};
use mcsm_ui::{
    BtnStyle, Rise as _, button, card, reveal, spinner,
    tokens::{StyledText as _, color, size, text},
};

use crate::{
    line::{AFTER_THE_GAME, with},
    parts::{caption, header, said, setting},
    shell::Shell,
    shown::{Login, Update},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

impl Shell {
    pub(crate) fn settings_page(&self, arrived: f32, cx: &mut Context<Self>) -> AnyElement {
        let title = div().text(text::TITLE).child(said("title", "설정"));
        let row = |row: gpui_kit::Div| row.min_h(size::APP_ROW).py(size::APP_ROW_PAD);
        let rows = card()
            .flex_none()
            .px(size::FORM_PAD_X)
            .py(size::APP_ROWS_PAD_Y)
            .child(row(self.account_row(cx)))
            .child(row(self.version_row(cx)));
        div()
            .flex()
            .flex_col()
            .child(header(title, None::<AnyElement>, None::<AnyElement>))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(size::CARD_GAP)
                    .risen(arrived, size::ARRIVE)
                    .child(rows)
                    .child(
                        caption(said("not-official", "마인크래프트의 공식 제품이 아닙니다"))
                            .px(size::FORM_PAD_X),
                    ),
            )
            .into_any_element()
    }

    fn account_row(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let shown = self.shown(cx);
        let name = shown.player.as_ref().map(|player| player.name.clone());
        let (who, control) = match shown.login {
            Login::In => {
                let why = if shown.playing.is_some() {
                    Some("게임이 끝난 뒤 할 수 있습니다")
                } else if shown.doing.is_some() {
                    Some("받은 뒤 할 수 있습니다")
                } else {
                    None
                };
                let out = button("sign-out", "로그아웃", BtnStyle::Secondary)
                    .disabled(why.is_some())
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.launcher.read(cx).desk().sign_out();
                    }));
                let out = match why {
                    Some(why) => out.reason(why),
                    None => out,
                };
                (name.unwrap_or_default(), out)
            }
            Login::Asking => (
                "브라우저에서 로그인하세요".into(),
                button("stop-sign-in", "취소", BtnStyle::Secondary).on_click(
                    cx.listener(|shell, _, _, cx| shell.launcher.read(cx).desk().stop_sign_in()),
                ),
            ),
            Login::Out(_) => (
                "로그인하지 않음".into(),
                button("sign-in", "로그인", BtnStyle::Primary).on_click(
                    cx.listener(|shell, _, _, cx| shell.launcher.read(cx).desk().sign_in()),
                ),
            ),
        };
        setting(
            said("account", "계정"),
            [caption(said("account-name", who))],
            Some(control),
        )
    }

    fn version_row(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let shown = self.shown(cx);
        // One blue button at a time.
        let style = match shown.login {
            Login::Out(_) => BtnStyle::Secondary,
            _ => BtnStyle::Primary,
        };
        let get = |word: &'static str| {
            button("update", word, style)
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.launcher.read(cx).desk().update();
                }))
                .into_any_element()
        };
        let (under, control) = match &shown.update {
            Update::Never => (None, None),
            Update::Newest => {
                let look = button("look-for-update", "지금 확인", BtnStyle::Secondary).on_click(
                    cx.listener(|shell, _, _, cx| {
                        shell.launcher.read(cx).desk().look_for_update();
                    }),
                );
                let look = Some(look.into_any_element());
                (Some("가장 새 버전입니다".to_string()), look)
            }
            Update::New(new) => {
                let new = with(new, "이", "가");
                (
                    Some(format!("새 버전 {new} 나왔습니다")),
                    Some(get("업데이트")),
                )
            }
            Update::Fetched(_) if shown.playing.is_some() => (Some(AFTER_THE_GAME.into()), None),
            Update::Fetching(_) | Update::Fetched(_) => {
                let turns = Some(spinner().into_any_element());
                (Some("업데이트 받는 중".into()), turns)
            }
            Update::Failed(_) => {
                let again = Some(get("다시 시도"));
                (Some("업데이트를 받지 못했습니다".into()), again)
            }
            Update::Done(_) => (Some("업데이트했습니다".into()), None),
        };
        let version = match &shown.update {
            Update::Done(new) => new,
            _ => VERSION,
        };
        setting(
            said("version", format!("버전 {version}")),
            [reveal("version-said", under, |under, _, _| {
                caption(said("version-state", under)).text_color(color::DIM)
            })],
            control,
        )
    }
}
