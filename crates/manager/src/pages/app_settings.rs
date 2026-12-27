//! The settings of the app itself: its version and newer ones, what closing the
//! window does, what is done for every server, how often the servers are read, which Java, where new servers are
//! made, where Java and the cache are, and the folder of the logs.
//!
//! What is chosen is written at once; the model writes one after the other and
//! puts back what a failed write did not keep.

use std::path::PathBuf;

use gpui_kit::{
    App, Context, Div, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Pixels, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    model::JavaVendor,
    places::Kind,
    store::{AppSettings, CloseBehavior, Pace},
};
use mcsm_ui::{
    BtnStyle, IconName, button, card, radio_rows, segmented, switch,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    app::{AppModel, Page},
    backend::{Fut, ParentFolder},
    messages::{Notice, explain, kind_of},
    open::OpenError,
    pages::{OWN_FOLDER, update},
    shell::line,
};

pub const TITLE: &str = "구동기 설정";

const LOCKED: &str = "이 폴더에는 쓸 수 없습니다. 다른 폴더를 고르세요";
const ONE_DRIVE: &str = "OneDrive 안의 폴더는 월드가 손상될 수 있어 다른 폴더를 권합니다";

const CLOSE: [(CloseBehavior, &str); 2] = [
    (CloseBehavior::Background, "백그라운드에서 계속 실행"),
    (CloseBehavior::StopServers, "서버도 함께 끄기"),
];
const JAVA: [(JavaVendor, &str, &str); 2] = [
    (
        JavaVendor::Mojang,
        "Mojang",
        "1.16.5 이하 서버는 Adoptium을 씁니다",
    ),
    (JavaVendor::Adoptium, "Adoptium", ""),
];

const REVIVE: &str = "비정상 종료되면 다시 켜기";
const WITH_WINDOWS: &str = "Windows를 켤 때 구동기도 켜기";
const WITH_WINDOWS_NOTE: &str = "예약은 구동기가 켜져 있어야 동작합니다";

const PACE_TITLE: &str = "성능 정보를 읽는 간격";
/// In the order of [`Pace::ALL`].
const PACES: [&str; 3] = ["1초", "5초", "10초"];

/// Where Java and the cache are if the user chose nothing. Not as it is on the disk,
/// which can name the user.
const OWN_PLACE: &str = r"%LOCALAPPDATA%\mc-server-manager";
const MOVES: &str = "바꾸면 받아 둔 것을 옮기고 구동기를 다시 켭니다";

/// The parts of the page, from the top.
const PARTS: usize = 8;

/// Whether Windows starts the app, which is kept by Windows and not in the settings.
#[derive(Default)]
struct WithWindows {
    /// `None` until it was read: the switch cannot be used until then.
    on: Option<bool>,
    /// It is being written, so it is not read meanwhile: the answer could be of before.
    setting: bool,
    /// Counts the reads and writes: only the answer to the latest read counts.
    asked: u64,
    /// That it cannot be read was said once.
    told: bool,
}

pub struct AppSettingsPage {
    model: Entity<AppModel>,
    front: bool,
    /// What was found out about a folder for new servers.
    checked: Option<(PathBuf, ParentFolder)>,
    /// The folder that is being looked at, so that it is asked about once,
    /// with the number of that check.
    checking: Option<(u64, PathBuf)>,
    /// How many checks were made: an answer counts for the newest only.
    checks: u64,
    /// Number of the latest folder that was picked: an older one that is still
    /// being looked at changes nothing any more.
    picked: u64,
    /// Why a folder that was picked was not taken.
    refused: Option<&'static str>,
    with_windows: WithWindows,
    parts: [FocusHandle; PARTS],
    scroll: ScrollHandle,
    focused: Option<usize>,
}

impl AppSettingsPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        let mut page = AppSettingsPage {
            front: false,
            checked: None,
            checking: None,
            checks: 0,
            picked: 0,
            refused: None,
            with_windows: WithWindows::default(),
            parts: std::array::from_fn(|_| cx.focus_handle()),
            scroll: ScrollHandle::new(),
            focused: None,
            model,
        };
        page.sync(window, cx);
        page
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let front = model.page() == Page::AppSettings && !model.quitting();
        let dir = model
            .settings()
            .map(|settings| settings.servers_dir.clone());
        let appeared = front && !self.front;
        self.front = front;
        if appeared {
            self.refused = None;
            self.checked = None;
            // A drive can have come back. Not from in here: the model is just told of.
            let model = self.model.clone();
            cx.defer(move |cx| {
                model.update(cx, |model, cx| model.look_at_places(false, cx));
            });
            self.look_with_windows(cx);
        }
        let unknown = dir.filter(|dir| {
            front
                && self.checked.as_ref().is_none_or(|(of, _)| of != dir)
                && self.checking.as_ref().is_none_or(|(_, of)| of != dir)
        });
        if let Some(dir) = unknown {
            self.check(dir, window, cx);
        }
        cx.notify();
    }

    fn check(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let is = self.model.read(cx).backend().check_parent(dir.clone());
        self.checks += 1;
        let number = self.checks;
        self.checking = Some((number, dir.clone()));
        cx.spawn_in(window, async move |page, cx| {
            let is = is.await;
            let _ = page.update(cx, |page, cx| {
                // Another check can have been asked for meanwhile.
                if page.checking.as_ref().is_some_and(|(of, _)| *of == number) {
                    page.checking = None;
                    page.checked = Some((dir, is));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn change(&self, change: impl FnOnce(&mut AppSettings) + 'static, cx: &mut App) {
        self.model
            .update(cx, |model, cx| model.change_settings(change, cx));
    }

    fn look_with_windows(&mut self, cx: &mut Context<Self>) {
        if self.with_windows.setting {
            return;
        }
        self.with_windows.asked += 1;
        let number = self.with_windows.asked;
        let on = self.model.read(cx).backend().starts_with_windows();
        cx.spawn(async move |page, cx| {
            let on = on.await;
            let _ = page.update(cx, |page, cx| {
                if page.with_windows.asked != number {
                    return;
                }
                match on {
                    Ok(on) => page.with_windows.on = Some(on),
                    Err(error) => {
                        tracing::warn!(
                            kind = kind_of(&error),
                            "cannot read the start with Windows"
                        );
                        page.with_windows.on = None;
                        if !std::mem::replace(&mut page.with_windows.told, true) {
                            page.model.update(cx, |model, cx| {
                                model.fail("설정을 읽지 못했습니다", vec![explain(&error)], cx);
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows the switch as asked for at once, and puts it back if Windows refuses.
    fn start_with_windows(&mut self, on: bool, cx: &mut Context<Self>) {
        let state = &mut self.with_windows;
        if state.setting || state.on.is_none() {
            return;
        }
        let before = state.on.replace(on);
        state.setting = true;
        state.asked += 1;
        let model = self.model.clone();
        let set = model.read(cx).backend().set_starts_with_windows(on);
        cx.spawn(async move |page, cx| {
            let set = set.await;
            let _ = page.update(cx, |page, cx| {
                page.with_windows.setting = false;
                if set.is_err() {
                    page.with_windows.on = before;
                }
                cx.notify();
            });
            // Told also if the window has closed meanwhile.
            if let Err(error) = set {
                tracing::warn!(kind = kind_of(&error), "cannot set the start with Windows");
                cx.update(|cx| {
                    model.update(cx, |model, cx| {
                        model.fail("설정을 저장하지 못했습니다", vec![explain(&error)], cx);
                    });
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// What is done for all servers.
    fn server(&self, settings: &AppSettings, cx: &mut Context<Self>) -> Div {
        let page = cx.entity().downgrade();
        let revive = switch("restart-after-crash", REVIVE, settings.restart_after_crash).on_change(
            move |on, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.change(move |settings| settings.restart_after_crash = on, cx);
                });
            },
        );
        let state = &self.with_windows;
        let page = cx.entity().downgrade();
        let with_windows = switch("start-with-windows", WITH_WINDOWS, state.on == Some(true))
            .disabled(state.on.is_none() || state.setting)
            .on_change(move |on, _, cx| {
                let _ = page.update(cx, |page, cx| page.start_with_windows(on, cx));
            });
        let note = line("start-with-windows-note", WITH_WINDOWS_NOTE);
        div()
            .flex()
            .flex_col()
            .gap(size::CONTROL_GAP)
            .child(setting_row(REVIVE, None::<Div>, revive))
            .child(setting_row(
                WITH_WINDOWS,
                Some(div().child(note)),
                with_windows,
            ))
    }

    /// Lets the user pick where new servers are made, and takes it if it can
    /// be written to.
    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("고르기".into()),
        });
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let Ok(asked) = page.update(cx, |page, _| {
                page.picked += 1;
                page.picked
            }) else {
                return;
            };
            let is = backend.check_parent(dir.clone()).await;
            let _ = page.update(cx, |page, cx| {
                // The last choice wins, whichever is looked at first.
                if page.picked != asked {
                    return;
                }
                page.refused = unusable(is);
                if page.refused.is_none() {
                    page.checking = None;
                    page.checked = Some((dir.clone(), is));
                    page.change(move |settings| settings.servers_dir = dir, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lets the user pick where Java or the cache is kept.
    fn pick_place(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("고르기".into()),
        });
        let model = self.model.clone();
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            if let Some(dir) = paths.into_iter().next() {
                cx.update(|cx| model.update(cx, |model, cx| model.move_place(kind, dir, cx)));
            }
        })
        .detach();
    }

    /// Where Java and the cache are, each with what is wrong with it, and what changing
    /// them does or waits for.
    fn places(&self, cx: &mut Context<Self>) -> Div {
        let held = self.model.read(cx).holds_places(cx);
        div()
            .flex()
            .flex_col()
            .gap(size::FORM_GAP)
            .child(self.place(Kind::Java, held.is_some(), cx))
            .child(self.place(Kind::Cache, held.is_some(), cx))
            .child(
                div()
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(line("places-said", held.unwrap_or(MOVES))),
            )
    }

    fn place(&self, kind: Kind, held: bool, cx: &mut Context<Self>) -> Div {
        let (label, button_id, line_id, wrong_id, name) = match kind {
            Kind::Java => (
                "Java 폴더",
                "change-java",
                "java-dir",
                "java-wrong",
                "Java 폴더 바꾸기",
            ),
            Kind::Cache => (
                "캐시 폴더",
                "change-cache",
                "cache-dir",
                "cache-wrong",
                "캐시 폴더 바꾸기",
            ),
        };
        let kept = self.model.read(cx).kept_in(kind);
        let dir = kept
            .and_then(|kept| kept.chosen.as_ref())
            .map_or_else(|| OWN_PLACE.to_string(), |dir| dir.display().to_string());
        let wrong = kept.and_then(|kept| kept.wrong.as_ref());
        let wrong = wrong.map(|wrong| format!("{} {}", wrong.what, wrong.fix));
        let change = button(button_id, "바꾸기", BtnStyle::Secondary)
            .name(name)
            .disabled(held || kept.is_none())
            .on_click(cx.listener(move |page, _, _, cx| page.pick_place(kind, cx)));
        div()
            .flex()
            .flex_col()
            .gap(size::FORM_GAP)
            .child(
                div()
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(label),
            )
            .child(folder_row(line(line_id, dir), change))
            .when_some(wrong, |this, wrong| {
                this.child(
                    div()
                        .text(text::CAPTION)
                        .text_color(color::FAIL)
                        .child(line(wrong_id, wrong)),
                )
            })
    }

    /// Says so if `opened` did not work: "기록 폴더를" could not be opened.
    fn opening(
        &self,
        opened: Fut<Result<(), OpenError>>,
        what: &'static str,
        cx: &mut Context<Self>,
    ) {
        let model = self.model.clone();
        cx.spawn(async move |_, cx| {
            if let Err(error) = opened.await {
                tracing::warn!(?error, "cannot open what is the app's own");
                cx.update(|cx| {
                    model.update(cx, |model, cx| {
                        let notice = Notice {
                            what: format!("{what} 열지 못했습니다."),
                            fix: "잠시 뒤 다시 해보세요.".into(),
                        };
                        model.fail("열지 못했습니다", vec![notice], cx);
                    });
                });
            }
        })
        .detach();
    }

    fn folder(&self, settings: &AppSettings, cx: &mut Context<Self>) -> Div {
        let dir = settings.servers_dir.display().to_string();
        let warning = if let Some(why) = self.refused {
            Some((why, color::FAIL))
        } else {
            self.checked
                .as_ref()
                .filter(|(of, _)| *of == settings.servers_dir)
                .and_then(|(_, is)| match unusable(*is) {
                    Some(why) => Some((why, color::FAIL)),
                    None => is.one_drive.then_some((ONE_DRIVE, color::WAIT)),
                })
        };
        div()
            .flex()
            .flex_col()
            .gap(size::FORM_GAP)
            .child(folder_row(
                line("servers-dir", dir),
                button("change-dir", "바꾸기", BtnStyle::Secondary)
                    .name("만들 폴더 바꾸기")
                    .on_click(cx.listener(|page, _, window, cx| {
                        page.pick_folder(window, cx);
                    })),
            ))
            .when_some(warning, |this, (said, shade)| {
                this.child(
                    div()
                        .text(text::CAPTION)
                        .text_color(shade)
                        .child(line("folder-warning", said)),
                )
            })
    }
}

/// The name of a setting with what goes with it below, and its control at the right.
fn setting_row(
    name: &'static str,
    under: Option<impl IntoElement>,
    control: impl IntoElement,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(size::FORM_ROW_GAP)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text(text::LABEL).child(name))
                .when_some(under, |this, under| {
                    this.child(
                        div()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            .child(under),
                    )
                }),
        )
        .child(control)
}

/// Where something is, and the button that changes it.
fn folder_row(dir: impl IntoElement, change: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap(size::CONTROL_GAP)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .min_h(size::CONTROL)
                .flex()
                .items_center()
                .px(size::FIELD_PAD)
                .rounded(radius::CONTROL)
                .bg(color::MAIN)
                .text(text::CONSOLE)
                .child(dir),
        )
        .child(change)
}

/// Why no server can be made in a folder, if so.
fn unusable(is: ParentFolder) -> Option<&'static str> {
    if is.own {
        Some(OWN_FOLDER)
    } else {
        (!is.writable).then_some(LOCKED)
    }
}

/// A card with a title.
fn titled(id: &'static str, title: &'static str, body: impl IntoElement) -> Div {
    card()
        .px(size::FORM_PAD_X)
        .py(size::APP_CARD_PAD_Y)
        .child(
            div()
                .id(SharedString::from(format!("{id}-title")))
                .test_support()
                .role(Role::Heading)
                .aria_label(title)
                .text(text::HEADING)
                .mb(size::APP_TITLE_BELOW)
                .child(title),
        )
        .child(body)
}

impl Render for AppSettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(settings) = self.model.read(cx).settings().cloned() else {
            return div().into_any_element();
        };
        let parts = self.parts.clone();

        // The keyboard can reach a part that is scrolled out of the page.
        let focused = parts
            .iter()
            .position(|part| part.contains_focused(window, cx));
        if focused != self.focused {
            self.focused = focused;
            if let Some(part) = focused
                && window.last_input_was_keyboard()
            {
                self.scroll.scroll_to_item(part);
            }
        }

        let close_rows = CLOSE.map(|(_, label)| (label, ""));
        let close = CLOSE
            .iter()
            .position(|(choice, _)| *choice == settings.close)
            .unwrap_or_default();
        let java_rows = JAVA.map(|(_, label, help)| (label, help));
        let java = JAVA
            .iter()
            .position(|(vendor, ..)| *vendor == settings.java_vendor)
            .unwrap_or_default();

        let page = cx.entity().downgrade();
        let close = radio_rows("close", &close_rows, close)
            .name("창을 닫을 때")
            .on_select(move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some((choice, _)) = CLOSE.get(ix) {
                        let choice = *choice;
                        page.change(move |settings| settings.close = choice, cx);
                    }
                });
            });
        let page = cx.entity().downgrade();
        let java = radio_rows("vendor", &java_rows, java)
            .name("Java")
            .on_select(move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some((vendor, ..)) = JAVA.get(ix) {
                        let vendor = *vendor;
                        page.change(move |settings| settings.java_vendor = vendor, cx);
                    }
                });
            });

        let page = cx.entity().downgrade();
        let chosen = Pace::ALL
            .iter()
            .position(|pace| *pace == settings.look_pace)
            .unwrap_or_default();
        let pace = segmented("pace", &PACES, chosen)
            .name(PACE_TITLE)
            .on_select(move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some(pace) = Pace::ALL.get(ix) {
                        let pace = *pace;
                        page.change(move |settings| settings.look_pace = pace, cx);
                    }
                });
            });
        // As wide as its choices, not as the card.
        let pace = div().flex().child(pace);

        let about = div()
            .flex()
            .items_center()
            .gap(size::CONTROL_GAP)
            .child(
                button("open-logs", "기록 폴더 열기", BtnStyle::Secondary)
                    .icon(IconName::FolderOpen)
                    .on_click(cx.listener(|page, _, _, cx| {
                        let opened = page.model.read(cx).backend().open_logs();
                        page.opening(opened, "기록 폴더를", cx);
                    })),
            )
            .child(
                button("open-notices", "라이선스 보기", BtnStyle::Secondary)
                    .icon(IconName::FileText)
                    .on_click(cx.listener(|page, _, _, cx| {
                        let opened = page.model.read(cx).backend().open_notices();
                        page.opening(opened, "라이선스 파일을", cx);
                    })),
            );
        let cards = [
            titled("update", "버전", update::body(&self.model, cx)),
            titled("close", "창을 닫을 때", close),
            titled("server", "서버", self.server(&settings, cx)),
            titled("pace", PACE_TITLE, pace),
            titled("vendor", "Java", java),
            titled("folder", "새 서버를 만들 폴더", self.folder(&settings, cx)),
            titled("places", "Java와 캐시 폴더", self.places(cx)),
            div().child(about),
        ];
        let cards = div()
            .id("app-settings-page")
            .test_support()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap(size::CARD_GAP)
            .children(
                cards
                    .into_iter()
                    .zip(&parts)
                    .enumerate()
                    .map(|(ix, (card, part))| {
                        div()
                            .id(("part", ix))
                            .flex_none()
                            .track_focus(part)
                            .child(card)
                    }),
            );
        with_scrollbar(cards, "app-settings-bar", &self.scroll, Pixels::ZERO).into_any_element()
    }
}
