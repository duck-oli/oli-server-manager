//! The settings of the launcher: the account, its folder and the version.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::update::LAUNCHER_SETUP;
use mcsm_link::Who;
use mcsm_ui::{
    BtnStyle, IconName, Rise as _, button, card, progress_bar, reveal, spinner,
    tokens::{StyledText as _, color, size, text},
};

use crate::{
    account::Out,
    backend::Reach,
    line::{
        Act, Big, FETCHES_UPDATE, Mark, NOT_LOOKED, NOT_UPDATED, SET_UP_ANEW, SOON_BACK,
        of_account, so_far, waits_for, with,
    },
    parts::{caption, cut, header, said, setting},
    shell::Shell,
    shown::{Bytes, Login, Update},
};

/// As the button in the rail is called, too.
pub(crate) const TITLE: &str = "런처 설정";

const VERSION: &str = env!("CARGO_PKG_VERSION");

impl Shell {
    pub(crate) fn settings_page(&self, arrived: f32, cx: &mut Context<Self>) -> AnyElement {
        let title = div().text(text::TITLE).child(said("title", TITLE));
        let row = |row: gpui_kit::Div| {
            let row = row.min_h(size::APP_ROW).py(size::APP_ROW_PAD);
            row.gap(size::FORM_ROW_GAP)
        };
        let rows = card()
            .flex_none()
            .px(size::FORM_PAD_X)
            .py(size::APP_ROWS_PAD_Y)
            .child(row(self.account_row(cx)))
            .children(self.place_row(cx).map(row))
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
        let mut fails = false;
        let mut controls = Vec::new();
        let mut off = None;
        let who = match of_account(shown) {
            None => {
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
                off = why;
                let out = match why {
                    Some(why) => out.reason(why),
                    None => out,
                };
                controls.push(out);
                name.unwrap_or_default()
            }
            // As on the page of a server, with the big button of there beside the others.
            Some(line) => {
                fails = line.mark == Mark::Fail;
                let first_is_main = line.first_is_main();
                for (at, act) in line.acts.iter().enumerate() {
                    let style = match at == 0 && first_is_main {
                        true => BtnStyle::Primary,
                        false => BtnStyle::Secondary,
                    };
                    let id = SharedString::from(format!("account-{}", act.key(&line.text)));
                    let act: Act = act.clone();
                    controls.push(button(id, act.word(), style).on_click(cx.listener(
                        move |shell, _, _, cx| {
                            shell.launcher.read(cx).desk().act_on_account(&act);
                        },
                    )));
                }
                if line.big == Big::SignIn {
                    controls.push(button("sign-in", "로그인", BtnStyle::Primary).on_click(
                        cx.listener(|shell, _, _, cx| shell.launcher.read(cx).desk().sign_in()),
                    ));
                }
                match shown.login {
                    Login::Out(None | Some(Out::Expired)) => "로그인하지 않음".into(),
                    _ => line.text,
                }
            }
        };
        let who =
            caption(said("account-name", who)).when(fails, |this| this.text_color(color::FAIL));
        let why = off.map(|why| caption(said("sign-out-why", why)));
        let under = [who].into_iter().chain(why);
        setting(said("account", "계정"), under, Some(beside(controls)))
    }

    /// The one folder of the launcher. None where there is none to show.
    fn place_row(&self, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let place = self.shown(cx).place.clone();
        if place.as_os_str().is_empty() {
            return None;
        }
        let open = button("open-place", "열기", BtnStyle::Secondary)
            .icon(IconName::FolderOpen)
            .name("설치 위치 열기")
            .on_click(cx.listener(|shell, _, _, cx| {
                shell.launcher.read(cx).desk().open_place();
            }));
        // As the folder of a game is shown: its end is what tells it apart.
        let place = super::own::shown_place(&place);
        let path = div()
            .text_color(color::DIM)
            .child(cut("place-path", place, text::CONSOLE, false).at_its_front());
        Some(setting(said("place", "설치 위치"), [path], Some(open)))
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
        let look = |word: &'static str| {
            button("look-for-update", word, BtnStyle::Secondary).on_click(cx.listener(
                |shell, _, _, cx| {
                    shell.launcher.read(cx).desk().look_for_update();
                },
            ))
        };
        let stop = || {
            button("stop-update", "취소", BtnStyle::Secondary)
                .name("업데이트 취소")
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.launcher.read(cx).desk().stop_update();
                }))
                .into_any_element()
        };
        let under = |text: &str| {
            Some(Under {
                text: text.into(),
                fails: false,
                bar: None,
            })
        };
        let fault = |text: &str| {
            Some(Under {
                text: text.into(),
                fails: true,
                bar: None,
            })
        };
        let mut head = format!("버전 {VERSION}");
        let (under, control) = match &shown.update {
            Update::Never => {
                let managers = &shown.managers;
                let is_old = |one: Reach| one == Reach::Outdated(Who::Launcher);
                let is_old = managers.iter().any(|one| is_old(one.reach));
                let get = button("get-setup", Act::GetSetup.word(), style)
                    .on_click(|_, _, cx| cx.open_url(LAUNCHER_SETUP));
                // Only then it has to be.
                let under = is_old.then(|| under(SET_UP_ANEW)).flatten();
                (under, Some(get.into_any_element()))
            }
            Update::Unknown => (None, Some(look("지금 확인").into_any_element())),
            Update::Looking => {
                let look = look("지금 확인").disabled(true).into_any_element();
                (under("새 버전이 있는지 확인하는 중"), Some(look))
            }
            Update::NotFound => {
                let look = look("지금 확인").into_any_element();
                (fault(NOT_LOOKED), Some(look))
            }
            Update::Newest => {
                let look = look("지금 확인").into_any_element();
                (under("가장 새 버전입니다"), Some(look))
            }
            Update::New(new) => {
                let new = with(new, "이", "가");
                head = format!("새 버전 {new} 나왔습니다");
                (
                    under(&format!("지금 버전 {VERSION}")),
                    Some(get("업데이트")),
                )
            }
            Update::Fetching(new, bytes) if bytes.total > 0 => {
                head = format!("새 버전 {new} 받는 중");
                let far = Under {
                    text: so_far(*bytes),
                    fails: false,
                    bar: Some(*bytes),
                };
                (Some(far), Some(stop()))
            }
            Update::Fetching(..) => (under(FETCHES_UPDATE), Some(stop())),
            Update::Fetched(new) => {
                head = format!("새 버전 {} 받았습니다", with(new, "을", "를"));
                match waits_for(shown) {
                    Some(waits) => (under(waits), Some(stop())),
                    None => (under(SOON_BACK), Some(spinner().into_any_element())),
                }
            }
            Update::Failed(_) => (fault(NOT_UPDATED), Some(get("다시 시도"))),
            Update::Done(new) => {
                head = format!("버전 {new}");
                (under("업데이트했습니다"), None)
            }
        };
        setting(
            said("version", head),
            [reveal("version-said", under, |under, _, _| {
                let Under { text, fails, bar } = under;
                let bar = bar.map(|bytes| {
                    let part = bytes.done as f32 / bytes.total.max(1) as f32;
                    let name = format!("업데이트 받는 중 {text}");
                    let bar = progress_bar(part, name.into()).id("update-bar");
                    div().py(size::FORM_GAP).child(bar)
                });
                let ink = if fails { color::FAIL } else { color::DIM };
                let text = caption(said("version-state", text)).text_color(ink);
                div().flex().flex_col().children(bar).child(text)
            })],
            control,
        )
    }
}

/// What is below the version.
#[derive(Clone)]
struct Under {
    text: String,
    fails: bool,
    bar: Option<Bytes>,
}

fn beside(controls: Vec<impl IntoElement>) -> gpui_kit::Div {
    let row = div().flex().flex_none().gap(size::CONTROL_GAP);
    row.children(controls)
}
