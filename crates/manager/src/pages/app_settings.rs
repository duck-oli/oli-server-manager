//! The settings of the app itself, in parts that a list at the left names: what
//! closing the window does and how the app starts and reads, what is done for
//! every server, the backups, Java and where things are kept, and the version
//! with the folder of the logs.
//!
//! What is chosen is written at once; the model writes one after the other and
//! puts back what a failed write did not keep.

use std::path::PathBuf;

use gpui_kit::{
    App, Context, Div, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Pixels, Point, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    Error,
    model::JavaVendor,
    places::Kind,
    rights::{Need, Use},
    store::{AppSettings, CloseBehavior, Pace},
};
use mcsm_ui::{
    BtnStyle, SideItem, SideMark, SideRow,
    bar::format_size,
    button, card, radio_rows, segmented, side_list,
    tokens::{StyledText as _, color, size, text},
    with_scrollbar,
};

mod cards;

use cards::{Limit, Total, WithWindows};

use crate::{
    app::{AppModel, Page, Part, WAITS, Wanted},
    backend::{Fut, ParentFolder},
    messages::{Notice, explain, kind_of},
    open::OpenError,
    pages::{OWN_FOLDER, said_of_locked, update},
    shell::line,
};

pub const TITLE: &str = "구동기 설정";

const LOCKED: &str = "이 폴더에는 쓸 수 없습니다. 다른 폴더를 고르세요";
pub(super) const ONE_DRIVE: &str =
    "OneDrive 안의 폴더는 월드가 손상될 수 있어 다른 폴더를 권합니다";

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

const PACE_TITLE: &str = "성능 정보를 읽는 간격";
/// In the order of [`Pace::ALL`].
const PACES: [&str; 3] = ["1초", "5초", "10초"];

/// Where Java and the cache are if the user chose nothing. Not as it is on the disk,
/// which can name the user.
const OWN_PLACE: &str = r"%LOCALAPPDATA%\mc-server-manager";
const MOVES: &str = "바꾸면 받아 둔 것을 옮기고 구동기를 다시 켭니다";

/// The parts of the page, as the list at its left names them.
const PARTS: [(Part, &str); 5] = [
    (Part::General, "일반"),
    (Part::Server, "서버"),
    (Part::Backup, "백업"),
    (Part::Java, "Java와 폴더"),
    (Part::About, "정보"),
];
const LIST: &str = "분류";

/// No part has more cards than this.
const CARDS: usize = 2;
/// Where the card of the folders is among those of [`Part::Java`].
const PLACES_CARD: usize = 1;

/// The kept cores, as far as they were counted.
#[derive(Default)]
struct Kept {
    /// How many there are, and what they take.
    counted: Option<(usize, u64)>,
    /// Number of the newest counting.
    asked: u64,
    emptying: bool,
}

pub struct AppSettingsPage {
    model: Entity<AppModel>,
    front: bool,
    part: Part,
    /// The latest asking for a part that was seen.
    part_asked: u64,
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
    refused: Option<SharedString>,
    with_windows: WithWindows,
    limit: Limit,
    total: Total,
    kept: Kept,
    /// Whether what `--demo total` shows was done.
    demo_applied: bool,
    /// The cards of the part that is shown, from the top.
    cards: [FocusHandle; CARDS],
    scroll: ScrollHandle,
    focused: Option<usize>,
}

impl AppSettingsPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        let limit = Limit::new(&model, window, cx);
        let mut page = AppSettingsPage {
            front: false,
            part: Part::default(),
            // Also what was asked before there was a page is still to be shown.
            part_asked: 0,
            checked: None,
            checking: None,
            checks: 0,
            picked: 0,
            refused: None,
            with_windows: WithWindows::default(),
            limit,
            total: Total::default(),
            kept: Kept::default(),
            demo_applied: false,
            cards: std::array::from_fn(|_| cx.focus_handle()),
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
        let (asked, wanted) = model.part_asked();
        if appeared {
            // Each way in begins at the first part, but for one that was asked for.
            self.show_part(Part::default(), cx);
            self.refused = None;
            self.checked = None;
            // A drive can have come back. Not from in here: the model is just told of.
            let model = self.model.clone();
            cx.defer(move |cx| {
                model.update(cx, |model, cx| model.look_at_places(false, cx));
            });
        }
        if front && asked != self.part_asked {
            self.part_asked = asked;
            self.show_part(wanted, cx);
        }
        self.sync_cards(appeared, window, cx);
        if appeared {
            self.count_cores(cx);
        }
        self.show_demo(window, cx);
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

    /// `--demo kept-cores` has the card of the kept cores in view.
    fn show_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.front || !self.model.update(cx, |model, _| model.take_kept_demo()) {
            return;
        }
        self.show_part(Part::Java, cx);
        // It stays in view, also in a window that is made smaller.
        cx.observe_window_bounds(window, |page, _, cx| {
            page.scroll.scroll_to_item(PLACES_CARD);
            cx.notify();
        })
        .detach();
        cx.defer_in(window, |page, _, cx| {
            page.scroll.scroll_to_item(PLACES_CARD);
            cx.notify();
        });
    }

    /// Shows another part, from its top.
    fn show_part(&mut self, part: Part, cx: &mut Context<Self>) {
        if self.part == part {
            return;
        }
        self.part = part;
        self.focused = None;
        self.scroll.set_offset(Point::default());
        cx.notify();
    }

    /// Asks how many cores are kept and what they take.
    fn count_cores(&mut self, cx: &mut Context<Self>) {
        self.kept.asked += 1;
        let asked = self.kept.asked;
        let counted = self.model.read(cx).backend().kept_cores();
        cx.spawn(async move |page, cx| {
            let counted = counted.await;
            let _ = page.update(cx, |page, cx| {
                if page.kept.asked == asked {
                    page.kept.counted = Some(counted);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn empty_cores(&mut self, cx: &mut Context<Self>) {
        if self.kept.emptying {
            return;
        }
        let emptied = self.model.read(cx).backend().empty_cores();
        self.kept.emptying = true;
        cx.notify();
        let model = self.model.clone();
        cx.spawn(async move |page, cx| {
            let emptied = emptied.await;
            if let Err(error) = emptied {
                tracing::warn!(kind = kind_of(&error), "cannot empty the kept cores");
                cx.update(|cx| {
                    model.update(cx, |model, cx| {
                        model.fail("보관한 코어를 비우지 못했습니다", vec![explain(&error)], cx);
                    });
                });
            }
            let _ = page.update(cx, |page, cx| {
                page.kept.emptying = false;
                // What is in use stays.
                page.count_cores(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The cores that are kept, with what removes them. Servers have copies of
    /// their own, so running ones are nothing to wait for, and one that is in use
    /// is left where it is.
    fn kept_cores(&self, cx: &mut Context<Self>) -> Div {
        let said = match self.kept.counted {
            None => String::new(),
            Some((0, _)) => "없음".to_string(),
            Some((count, bytes)) => format!("{count}개, {}", format_size(bytes)),
        };
        let none = self.kept.counted.is_none_or(|(count, _)| count == 0);
        let empty = button("empty-cores", "비우기", BtnStyle::Secondary)
            .name("보관한 코어 비우기")
            .disabled(none || self.kept.emptying)
            .on_click(cx.listener(|page, _, _, cx| page.empty_cores(cx)));
        setting_row("보관한 코어", Some(line("kept-cores", said)), empty)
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

    /// Lets the user pick where new servers are made, and takes it if it can
    /// be written to. For one that takes rights Windows is asked first.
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
            let mut is = backend.check_parent(dir.clone()).await;
            let mut refused = None;
            if !is.own && !is.writable && is.rights == Need::Rights {
                let Ok(allowed) = page.update(cx, |page, cx| {
                    let (backend, of) = (page.model.read(cx).backend().clone(), dir.clone());
                    let work = move || backend.check_folder_rights(of.clone(), Use::Servers);
                    page.model.update(cx, |model, cx| {
                        model.with_rights(Wanted::ServersDir, work, cx)
                    })
                }) else {
                    return;
                };
                match allowed.await {
                    // Looked at again: it can be written to now.
                    Ok(()) => is = backend.check_parent(dir.clone()).await,
                    // Pressed while Windows was asked about something else.
                    Err(Error::Cancelled) => return,
                    Err(error) => {
                        let why = explain(&error);
                        refused = Some(format!("{} {}", why.what, why.fix).into());
                    }
                }
            }
            let _ = page.update(cx, |page, cx| {
                // The last choice wins, whichever is looked at first.
                if page.picked != asked {
                    return;
                }
                // One that takes rights all the same is not taken either.
                page.refused = refused
                    .or_else(|| unusable(is))
                    .or_else(|| (!is.writable).then(|| LOCKED.into()));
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

    /// Where Java and the cache are, each with what is wrong with it, what changing
    /// them does or waits for, and the cores that are kept: a line each.
    fn places(&self, cx: &mut Context<Self>) -> [Div; 4] {
        let held = self.model.read(cx).holds_places(cx);
        let said = div()
            .py(size::APP_ROW_PAD)
            .text(text::CAPTION)
            .text_color(color::DIM)
            .child(line("places-said", held.unwrap_or(MOVES)));
        [
            self.place(Kind::Java, held.is_some(), cx),
            self.place(Kind::Cache, held.is_some(), cx),
            said,
            // Below what is said of the folders, which is not said of these.
            self.kept_cores(cx),
        ]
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
        let waits = self.model.read(cx).asks_rights(&Wanted::Place(kind));
        let change = button(button_id, "바꾸기", BtnStyle::Secondary)
            .name(name)
            .disabled(held || kept.is_none())
            .turns(waits, WAITS)
            .on_click(cx.listener(move |page, _, _, cx| page.pick_place(kind, cx)));
        let under = div()
            .flex()
            .flex_col()
            .child(line(line_id, dir))
            .when_some(wrong, |this, wrong| {
                this.child(div().text_color(color::FAIL).child(line(wrong_id, wrong)))
            });
        setting_row(label, Some(under), change)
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
        let waits = self.model.read(cx).asks_rights(&Wanted::ServersDir);
        let warning = if let Some(why) = &self.refused {
            Some((why.clone(), color::FAIL))
        } else {
            self.checked
                .as_ref()
                .filter(|(of, _)| *of == settings.servers_dir)
                .and_then(|(_, is)| match unusable(*is) {
                    Some(why) => Some((why, color::FAIL)),
                    None => is.one_drive.then_some((ONE_DRIVE.into(), color::WAIT)),
                })
        };
        let under = div()
            .flex()
            .flex_col()
            .child(line("servers-dir", dir))
            .when_some(warning, |this, (said, shade)| {
                this.child(div().text_color(shade).child(line("folder-warning", said)))
            });
        let change = button("change-dir", "바꾸기", BtnStyle::Secondary)
            .name("만들 폴더 바꾸기")
            .turns(waits, WAITS)
            .on_click(cx.listener(|page, _, window, cx| page.pick_folder(window, cx)));
        setting_row("새 서버를 만들 폴더", Some(under), change)
    }
}

/// Why no server can be made in a folder, if so. One that takes rights is not
/// said: they are asked for where they are needed.
fn unusable(is: ParentFolder) -> Option<SharedString> {
    if is.own {
        Some(OWN_FOLDER.into())
    } else if is.writable {
        None
    } else {
        said_of_locked(is.rights, LOCKED)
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

/// A card of settings, one under another.
fn rows(rows: impl IntoIterator<Item = Div>) -> Div {
    card()
        .flex()
        .flex_col()
        .px(size::FORM_PAD_X)
        .py(size::APP_ROWS_PAD_Y)
        .children(rows)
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
        .min_h(size::APP_ROW)
        .py(size::APP_ROW_PAD)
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

impl AppSettingsPage {
    /// The list of the parts. The one about the app itself has the dot that the
    /// button of the rail has.
    fn list(&self, new_version: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = PARTS.map(|(part, title)| {
            let mark = (part == Part::About && new_version).then_some(SideMark::News);
            SideRow::Item(SideItem::new(title).marked(mark))
        });
        let chosen = PARTS
            .iter()
            .position(|(part, _)| *part == self.part)
            .unwrap_or_default();
        let page = cx.entity().downgrade();
        side_list("app-parts", &rows, chosen)
            .name(LIST)
            .on_select(move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some((part, _)) = PARTS.get(ix) {
                        page.show_part(*part, cx);
                    }
                });
            })
    }

    /// What closing the window does, how the app starts and how often it reads.
    fn general(&self, settings: &AppSettings, cx: &mut Context<Self>) -> Vec<Div> {
        let labels = CLOSE.map(|(_, label)| (label, ""));
        let chosen = CLOSE
            .iter()
            .position(|(choice, _)| *choice == settings.close)
            .unwrap_or_default();
        let page = cx.entity().downgrade();
        let close = radio_rows("close", &labels, chosen)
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
        // As wide as its choices.
        let pace = setting_row(PACE_TITLE, None::<Div>, div().flex_none().child(pace));

        vec![
            titled("close", "창을 닫을 때", close),
            rows([self.with_windows_row(cx), pace]),
        ]
    }

    /// Which Java, where new servers are made, and where things are kept.
    fn java(&self, settings: &AppSettings, cx: &mut Context<Self>) -> Vec<Div> {
        let labels = JAVA.map(|(_, label, help)| (label, help));
        let chosen = JAVA
            .iter()
            .position(|(vendor, ..)| *vendor == settings.java_vendor)
            .unwrap_or_default();
        let page = cx.entity().downgrade();
        let vendor = radio_rows("vendor", &labels, chosen)
            .name("Java")
            .on_select(move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some((vendor, ..)) = JAVA.get(ix) {
                        let vendor = *vendor;
                        page.change(move |settings| settings.java_vendor = vendor, cx);
                    }
                });
            });
        let folders = [self.folder(settings, cx)]
            .into_iter()
            .chain(self.places(cx));
        vec![titled("vendor", "Java", vendor), rows(folders)]
    }

    /// The version and newer ones, the folder of the logs and the licenses.
    fn about(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let version = div()
            .flex()
            .flex_col()
            .justify_center()
            .min_h(size::APP_ROW)
            .py(size::APP_ROW_PAD)
            .child(update::body(&self.model, cx));
        let logs = button("open-logs", "열기", BtnStyle::Secondary)
            .name("기록 폴더 열기")
            .on_click(cx.listener(|page, _, _, cx| {
                let opened = page.model.read(cx).backend().open_logs();
                page.opening(opened, "기록 폴더를", cx);
            }));
        let licenses = button("open-notices", "보기", BtnStyle::Secondary)
            .name("라이선스 보기")
            .on_click(cx.listener(|page, _, _, cx| {
                let opened = page.model.read(cx).backend().open_notices();
                page.opening(opened, "라이선스 파일을", cx);
            }));
        vec![rows([
            version,
            setting_row("기록 폴더", None::<Div>, logs),
            setting_row("라이선스", None::<Div>, licenses),
        ])]
    }
}

impl Render for AppSettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(settings) = self.model.read(cx).settings().cloned() else {
            return div().into_any_element();
        };
        let handles = self.cards.clone();

        // The keyboard can reach a card that is scrolled out of the page.
        let focused = handles
            .iter()
            .position(|card| card.contains_focused(window, cx));
        if focused != self.focused {
            self.focused = focused;
            if let Some(card) = focused
                && window.last_input_was_keyboard()
            {
                self.scroll.scroll_to_item(card);
            }
        }

        let new_version = self.model.read(cx).has_update();
        let cards = match self.part {
            Part::General => self.general(&settings, cx),
            Part::Server => vec![rows(self.server(&settings, cx))],
            Part::Backup => vec![rows([self.backups(cx)])],
            Part::Java => self.java(&settings, cx),
            Part::About => self.about(cx),
        };
        let cards =
            div()
                .id("app-settings-page")
                .test_support()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .gap(size::CARD_GAP)
                .children(cards.into_iter().zip(&handles).enumerate().map(
                    |(ix, (card, handle))| {
                        div()
                            .id(("part", ix))
                            .flex_none()
                            .track_focus(handle)
                            .child(card)
                    },
                ));
        let cards = with_scrollbar(cards, "app-settings-bar", &self.scroll, Pixels::ZERO);
        let list = div()
            .flex_none()
            .w(size::SIDE_WIDTH_APP)
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.list(new_version, cx));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .gap(size::SIDE_BESIDE)
            .child(list)
            .child(cards.flex_1().min_w_0())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::{
        Desktop, Notification,
        demo::{Call, DemoBackend},
    };

    struct NoDesktop;

    impl Desktop for NoDesktop {
        fn quit(&self, _: &mut App) {}
        fn notify(&self, _: Notification) {}
        fn set_live(&self, _: usize) {}
        fn has_tray(&self) -> bool {
            true
        }
        fn minimize(&self, _: &mut Window) {}
    }

    /// Also where the button is pressed before it is drawn as dimmed.
    #[gpui_kit::test]
    fn the_kept_cores_are_not_emptied_twice_at_a_time(cx: &mut TestAppContext) {
        cx.update(mcsm_ui::init);
        let backend = Rc::new(DemoBackend::settings_mockup());
        let model = cx.update(|cx| AppModel::launch(backend.clone(), Rc::new(NoDesktop), cx));
        let page = cx.add_window({
            let model = model.clone();
            |window, cx| AppSettingsPage::new(model, window, cx)
        });
        page.update(cx, |page, _, cx| {
            page.empty_cores(cx);
            page.empty_cores(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let calls = backend.calls().into_iter();
        let emptied = calls.filter(|call| matches!(call, Call::EmptyCores));
        assert_eq!(emptied.count(), 1);
    }
}
