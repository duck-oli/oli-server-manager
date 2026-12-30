//! What the friend sets for a server in place of what its manager recommends, where its
//! game is, and taking it out of the list.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    component::WindowExt as _, div, prelude::FluentBuilder as _,
};
use mcsm_core::run::split_args;
use mcsm_ui::{
    BtnStyle, IconName, InputState, SliderState, Surface, button, card, checkbox,
    controls::SliderEvent,
    dialog,
    fields::InputEvent,
    keyed_focus, reveal, reveal_drawn, slider, text_input, toast,
    tokens::{StyledText as _, color, motion, size, text},
    whole_words, with_scrollbar,
};

use crate::{
    app::{Page, Tab},
    desk::{Desk, Moved, OnDisk, Seen},
    line::with,
    pages::contents::{waiting, waits},
    parts::{caption, cut, picked, said, setting},
    play::{self, LEAST, STEP, most},
    rail::key,
    shell::Shell,
    shown::{Id, Of, Shown},
};

const DELETE: &str = "삭제";
const NO_FOLDER: &str = "게임 폴더가 아직 없습니다";
const ONLY_HERE: &str = "내 런처에서만 사라집니다. 서버는 그대로입니다.";

#[derive(Default)]
pub(crate) struct Settings {
    /// The server whose folder was looked for since its settings are shown.
    looked: Option<Id>,
    fields: Option<Fields>,
    scroll: ScrollHandle,
    /// What came of the last folder that was picked.
    moved: Option<(Id, Moved)>,
}

/// The fields of a server, made when its settings are opened.
struct Fields {
    of: Id,
    memory: Entity<SliderState>,
    /// It is being dragged.
    slides: bool,
    jvm: Entity<InputState>,
    unclosed: bool,
    /// What the manager recommended when the fields were filled last.
    recommended: (u32, String),
    _heard: [Subscription; 2],
}

/// "4 GB", "1.5 GB".
fn gigabytes(mb: u32) -> String {
    match mb.is_multiple_of(1024) {
        true => format!("{} GB", mb / 1024),
        false => format!("{:.1} GB", f64::from(mb) / 1024.),
    }
}

/// What the manager recommends, as one would type it.
pub(crate) fn as_typed(options: &[String]) -> String {
    let quoted = options
        .iter()
        .map(|option| match option.contains(char::is_whitespace) {
            true => format!("\"{option}\""),
            false => option.clone(),
        });
    quoted.collect::<Vec<_>>().join(" ")
}

/// Where the game is. One of the launcher's own is told without the name of the user.
fn shown_folder(of: &Of, place: &Path) -> String {
    let folder = of.own.folder.as_ref().unwrap_or(&of.folder);
    folder_words(folder, of.own.folder.is_some(), place)
}

fn folder_words(folder: &Path, chosen: bool, place: &Path) -> String {
    match chosen {
        true => folder.display().to_string(),
        false => {
            let name = folder.file_name().unwrap_or_default();
            let name = Path::new(&shown_place(place)).join("games").join(name);
            name.display().to_string()
        }
    }
}

/// The one folder of the launcher as it is shown: the usual one without the name of
/// the user, and one the friend chose as it is.
pub(crate) fn shown_place(place: &Path) -> String {
    let local = std::env::var_os("LOCALAPPDATA");
    let usual = local.map(|local| Path::new(&local).join(crate::paths::APP_ID));
    if place.as_os_str().is_empty() || usual.is_some_and(|usual| usual == place) {
        r"%LOCALAPPDATA%\oli-launcher".to_owned()
    } else {
        place.display().to_string()
    }
}

/// Why the folder and the server itself are to be left alone now.
pub(crate) fn busy(shown: &Shown, id: &Id) -> Option<&'static str> {
    if shown.plays(id) {
        Some("게임이 끝난 뒤 할 수 있습니다")
    } else if shown.does(id) {
        Some("받은 뒤 할 수 있습니다")
    } else if shown.of.get(id).is_some_and(|of| of.moves > 0) {
        Some("폴더를 바꾼 뒤 할 수 있습니다")
    } else {
        None
    }
}

/// The folder of a game, or why there is none to open.
pub(crate) fn folder_to_open(shown: &Shown, id: &Id) -> Result<PathBuf, &'static str> {
    match shown.of.get(id) {
        // What was not looked for yet is looked for when it is opened.
        Some(of) if of.there != Some(false) => Ok(of.folder.clone()),
        _ => Err(NO_FOLDER),
    }
}

/// Whether the folder goes to the bin with its server, and which one that is.
pub(crate) struct Bin {
    on: bool,
    /// What was at its path when it was looked at last.
    there: Option<OnDisk>,
    /// The one the friend sees and agrees to. `None` while it is looked at.
    seen: Option<Seen>,
    /// When its path was drawn first.
    drawn: Option<Instant>,
    _looks: Task<()>,
}

impl Bin {
    fn new(on: bool, desk: Arc<dyn Desk>, id: Id, cx: &mut Context<Self>) -> Bin {
        let mut bin = Bin {
            on: false,
            there: None,
            seen: None,
            drawn: None,
            _looks: Task::ready(()),
        };
        // Also where the box is not ticked: without a folder it cannot be.
        bin.tick(on, desk, id, cx);
        bin
    }

    fn tick(&mut self, on: bool, desk: Arc<dyn Desk>, id: Id, cx: &mut Context<Self>) {
        (self.on, self.seen, self.drawn) = (on, None, None);
        self._looks = cx.spawn(async move |bin, cx| {
            let seen = desk.see_folder(&id).await;
            let _ = bin.update(cx, |bin, cx| {
                bin.there = Some(seen.there);
                bin.on &= matches!(seen.there, OnDisk::Folder(_));
                bin.seen = bin.on.then_some(seen);
                cx.refresh_windows();
            });
        });
    }

    /// Without a folder the box stays dim until it is looked at again, as once the friend is
    /// back. It is not ticked by that.
    pub(crate) fn look_again(&mut self, desk: Arc<dyn Desk>, id: Id, cx: &mut Context<Self>) {
        if self.why().is_some() {
            self.tick(false, desk, id, cx);
        }
    }

    fn is_ready(&self) -> bool {
        !self.on || self.seen.is_some()
    }

    /// Why the box cannot be ticked.
    fn why(&self) -> Option<&'static str> {
        match self.there {
            Some(OnDisk::Nothing) => Some(NO_FOLDER),
            Some(OnDisk::Unread) => Some("게임 폴더를 확인할 수 없습니다"),
            Some(OnDisk::Folder(_)) | None => None,
        }
    }

    /// Since when all that is agreed to can be read, in a question that `came` then. `None`
    /// while the path is not there whole.
    fn read_since(&self, came: Instant, cx: &App) -> Option<Instant> {
        match (self.on, self.drawn) {
            (false, _) => Some(came),
            (true, drawn) if cx.reduce_motion() => drawn,
            (true, drawn) => drawn.map(|drawn| drawn + motion::ENTER),
        }
    }
}

impl Shell {
    /// Makes the fields of the server whose settings are open.
    pub(crate) fn fill_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let launcher = self.launcher.read(cx);
        let (Page::Server(id), Tab::Settings) = (launcher.page().clone(), launcher.tab()) else {
            self.server.settings.fields = None;
            self.server.settings.moved = None;
            self.server.settings.looked = None;
            return;
        };
        if self.server.settings.looked.as_ref() != Some(&id) {
            self.launcher.read(cx).desk().look_for_folder(&id);
            self.server.settings.looked = Some(id.clone());
        }
        let has = self.server.settings.fields.as_ref();
        if has.is_some_and(|fields| fields.of == id) {
            return self.follow_the_manager(&id, window, cx);
        }
        self.server.settings.moved = None;
        let draft = launcher.draft(&id).map(str::to_string);
        let shown = launcher.shown();
        let Some((own, pack)) = shown
            .of
            .get(&id)
            .and_then(|of| Some((of.own.clone(), of.pack.clone()?)))
        else {
            // What is recommended is not known yet.
            self.server.settings.fields = None;
            return;
        };
        let advised = play::memory(None, pack.memory_mb, shown.memory_mb);
        let memory = own.memory_mb.unwrap_or(advised);
        let max = most(shown.memory_mb).max(memory);
        let slider = cx.new(|_| {
            SliderState::new()
                .min(LEAST.min(memory) as f32)
                .max(max as f32)
                .step(STEP as f32)
                .default_value(memory as f32)
        });
        let recommended = (advised, as_typed(&pack.jvm));
        let typed = own.jvm.unwrap_or_else(|| recommended.1.clone());
        let typed = draft.unwrap_or(typed);
        let unclosed = split_args(&typed).is_err();
        let jvm = cx.new(|cx| InputState::new(window, cx).default_value(typed));
        let of = id.clone();
        let slid = cx.subscribe(&slider, move |shell, _, event: &SliderEvent, cx| {
            // While it is dragged only the number beside it follows.
            let released = match event {
                SliderEvent::Release(value) => Some(value.end().round() as u32),
                _ => None,
            };
            if let Some(fields) = &mut shell.server.settings.fields {
                fields.slides = released.is_none();
            }
            if let Some(mb) = released {
                let own = (Some(mb) != shell.recommended(&of, cx).map(|it| it.0)).then_some(mb);
                shell.launcher.read(cx).desk().set_memory(&of, own);
            }
            cx.notify();
        });
        let of = id.clone();
        let written = cx.subscribe_in(
            &jvm,
            window,
            move |shell, input, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {}
                    InputEvent::PressEnter { .. } => {
                        return shell
                            .launcher
                            .update(cx, |launcher, _| launcher.keep_draft());
                    }
                    InputEvent::Blur => {
                        shell
                            .launcher
                            .update(cx, |launcher, _| launcher.keep_draft());
                        // It may follow the manager again.
                        return shell.follow_the_manager(&of, window, cx);
                    }
                    _ => return,
                }
                let typed = input.read(cx).value();
                if let Some(fields) = &mut shell.server.settings.fields {
                    fields.unclosed = split_args(&typed).is_err();
                    let filled_with = fields.recommended.1.clone();
                    shell.launcher.update(cx, |launcher, _| {
                        launcher.type_jvm(&of, &typed, filled_with);
                    });
                }
                cx.notify();
            },
        );
        self.server.settings.fields = Some(Fields {
            of: id,
            memory: slider,
            slides: false,
            jvm,
            unclosed,
            recommended,
            _heard: [slid, written],
        });
    }

    /// What the manager recommends now: the memory, and the options as one would type
    /// them.
    fn recommended(&self, id: &Id, cx: &App) -> Option<(u32, String)> {
        let shown = self.shown(cx);
        let pack = shown.of.get(id)?.pack.as_ref()?;
        let memory = play::memory(None, pack.memory_mb, shown.memory_mb);
        Some((memory, as_typed(&pack.jvm)))
    }

    /// Fills the fields that the friend has not touched with what is recommended now.
    fn follow_the_manager(&mut self, id: &Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(now) = self.recommended(id, cx) else {
            return;
        };
        let shown = self.shown(cx);
        let own = shown.of.get(id).map(|of| of.own.clone());
        let own = own.unwrap_or_default();
        let max = most(shown.memory_mb).max(now.0);
        let Some(fields) = &mut self.server.settings.fields else {
            return;
        };
        if fields.recommended == now {
            return;
        }
        // Nothing is changed under who types. It is filled once they leave it.
        let types = fields.jvm.read(cx).focus_handle(cx).is_focused(window);
        let before = fields.recommended.clone();
        fields.recommended.0 = now.0;
        if !types {
            fields.recommended.1.clone_from(&now.1);
        }
        if own.memory_mb.is_none() && !fields.slides && before.0 != now.0 {
            fields.memory.update(cx, |slider, cx| {
                slider.set_min(LEAST.min(now.0) as f32, window, cx);
                slider.set_max(max as f32, window, cx);
                slider.set_value(now.0 as f32, window, cx);
            });
        }
        // One that is typed at and cannot be taken yet is touched, too.
        let is_as_before = fields.jvm.read(cx).value().trim() == before.1;
        if !types && own.jvm.is_none() && is_as_before && before.1 != now.1 {
            fields
                .jvm
                .update(cx, |input, cx| input.set_value(now.1, window, cx));
        }
    }

    pub(crate) fn own_settings(
        &self,
        id: &Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The path is cut, and shown whole only to the mouse: also while the keyboard
        // is at one of its buttons.
        let (opens, changes) = (
            keyed_focus(&"open-folder".into(), window, cx),
            keyed_focus(&"change-folder".into(), window, cx),
        );
        let at_folder = (opens.is_focused(window) || changes.is_focused(window))
            && window.last_input_was_keyboard();
        let shown = self.shown(cx);
        let Some(of) = shown.of.get(id) else {
            return div().into_any_element();
        };
        let recommended = self.recommended(id, cx).map(|it| it.0);
        let folder = shown_folder(of, &shown.place);
        let busy = busy(shown, id);
        let fields = self.server.settings.fields.as_ref();
        let fields = fields.filter(|fields| fields.of == *id);
        let memory = fields.map(|fields| {
            let now = fields.memory.read(cx).value().end().round() as u32;
            let control = div()
                .w(size::SETTINGS_CONTROL)
                .min_h(size::CONTROL)
                .flex_none()
                .flex()
                .items_center()
                .gap(size::FORM_GAP)
                .child(div().flex_1().child(slider(&fields.memory, "메모리")))
                .child(
                    div()
                        .w(size::SLIDER_VALUE)
                        .flex_none()
                        .flex()
                        .justify_end()
                        .tabular()
                        .child(said("memory-now", gigabytes(now))),
                );
            let recommended = recommended.map(|mb| {
                caption(said(
                    "memory-recommended",
                    format!("추천 {}", gigabytes(mb)),
                ))
            });
            setting("메모리", recommended, Some(control))
        });
        let jvm = fields.map(|fields| {
            let field = text_input(&fields.jvm, "JVM 옵션", Surface::Card).mono();
            let field = match fields.unclosed {
                true => field.invalid("따옴표를 닫아 주세요"),
                false => field,
            };
            // As wide as the card, below its name.
            div()
                .flex()
                .flex_col()
                .justify_center()
                .gap(size::SETTINGS_WIDE_GAP)
                .min_h(size::SETTINGS_ROW)
                .py(size::SETTINGS_WIDE_PAD)
                .child(div().text(text::LABEL).child("JVM 옵션"))
                .child(field)
        });
        let reasoned = |button: mcsm_ui::controls::Btn| match busy {
            Some(why) => button.disabled(true).reason(why),
            None => button,
        };
        let (opened, picked, out) = (id.clone(), id.clone(), id.clone());
        let to_open = folder_to_open(shown, id);
        let not_there = to_open.as_ref().err().copied();
        let open = button("open-folder", "열기", BtnStyle::Secondary)
            .icon(IconName::FolderOpen)
            .name("게임 폴더 열기")
            .track_focus(&opens)
            .on_click(cx.listener(move |shell, _, _, cx| {
                if let Ok(folder) = &to_open {
                    shell.launcher.read(cx).desk().open_folder(&opened, folder);
                }
            }));
        let open = match not_there {
            Some(why) => open.disabled(true).reason(why),
            None => open,
        };
        let folder_buttons = div()
            .flex()
            .flex_none()
            .gap(size::CONTROL_GAP)
            .child(open)
            .child(reasoned(
                button("change-folder", "바꾸기", BtnStyle::Secondary)
                    .name("게임 폴더 바꾸기")
                    .track_focus(&changes)
                    .on_click(cx.listener(move |shell, _, _, cx| shell.pick_folder(&picked, cx))),
            ));
        let moved = self.server.settings.moved.as_ref();
        let moved = moved.filter(|(of, _)| of == id).map(|(_, moved)| *moved);
        let said_of_it = match moved {
            Some(Moved::No) => Some(("빈 폴더를 고르세요", color::FAIL)),
            Some(Moved::Closed) => Some((
                "이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요",
                color::FAIL,
            )),
            Some(Moved::LeftSome) => Some(("전에 쓰던 폴더의 파일은 그대로 남습니다", color::DIM)),
            Some(Moved::Done) | None => None,
        };
        let path = div()
            .text_color(color::DIM)
            .child(cut("game-folder", folder, text::CONSOLE, at_folder).at_its_front());
        // Of each server its own, so that none closes on another.
        let of_it = |what: &str| SharedString::from(format!("{what}-{}", key(id)));
        let why = |id: &'static str| busy.map(|why| caption(said(id, why)));
        let below = [
            path.into_any_element(),
            div().children(why("folder-why")).into_any_element(),
            reveal(of_it("folder-was"), said_of_it, |(words, ink), _, _| {
                caption(said("folder-said", words)).text_color(ink)
            })
            .into_any_element(),
        ];
        let folder = setting(said("folder", "게임 폴더"), below, Some(folder_buttons));
        let take_out = reasoned(button("take-out", DELETE, BtnStyle::Secondary).on_click(
            cx.listener(move |shell, _, window, cx| {
                shell.ask_to_delete(&out, false, window, cx);
            }),
        ));
        let take_out = setting("서버 삭제", why("take-out-why"), Some(take_out));
        let rows = div()
            .id("own-settings")
            .overflow_y_scroll()
            .track_scroll(&self.server.settings.scroll)
            .child(
                card()
                    .px(size::FORM_PAD_X)
                    .py(size::FORM_PAD_Y)
                    // They come once it is known what is recommended.
                    .child(reveal_drawn(of_it("memory"), memory))
                    .child(reveal_drawn(of_it("jvm"), jvm))
                    .child(folder)
                    .child(take_out),
            );
        let rows = with_scrollbar(
            rows,
            "own-settings-bar",
            &self.server.settings.scroll,
            gpui_kit::Pixels::ZERO,
        )
        .flex_shrink(1.);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(rows)
            .when(waits(shown, id), |this| this.child(waiting()))
            .into_any_element()
    }

    pub(crate) fn pick_folder(&mut self, id: &Id, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("고르기".into()),
        });
        let (desk, id) = (self.launcher.read(cx).desk().clone(), id.clone());
        cx.spawn(async move |shell, cx| {
            let folders = match self::picked(picked.await) {
                Ok(folders) => folders,
                Err(said) => {
                    let _ = shell.update(cx, |shell, cx| shell.say(said, cx));
                    return;
                }
            };
            let Some(folder) = folders.into_iter().next() else {
                return;
            };
            let moved = desk.set_folder(&id, folder).await;
            let _ = shell.update(cx, |shell, cx| {
                shell.server.settings.moved = Some((id, moved));
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks whether the server goes: from its settings and from its menu. `bin` is whether
    /// the box for its folder is ticked at first.
    pub(crate) fn ask_to_delete(
        &mut self,
        id: &Id,
        bin: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shown(cx).find(id).is_none() {
            return;
        }
        if let Some((_, before, _)) = self.asks_to_delete.take() {
            window.close_dialog_by_id(before, cx);
        }
        let name = self.shown(cx).name(id).to_string();
        let place = self.shown(cx).place.clone();
        let desk = self.launcher.read(cx).desk().clone();
        let bin = cx.new(|cx| Bin::new(bin, desk, id.clone(), cx));
        let (ticked, word, read) = (bin.clone(), bin.clone(), bin.clone());
        let (looks, answer) = (bin.downgrade(), bin);
        let came = cx.background_executor().now();
        let of = id.clone();
        let (launcher, id) = (self.launcher.clone(), id.clone());
        let (seen_by, of_seen) = (self.launcher.clone(), id.clone());
        let (can, of_can) = (self.launcher.clone(), id.clone());
        let home = self.rail.home.clone();
        let quoted = format!("'{name}'");
        let question = dialog(format!("{} 삭제할까요?", with(&quoted, "을", "를")))
            .body(move |_, cx| {
                let ticked = ticked.clone();
                let goes = ticked.read(cx).on;
                let path = ticked.read(cx).seen.as_ref().map(|seen| {
                    SharedString::from(folder_words(&seen.folder, seen.chosen, &place))
                });
                if path.is_some() && ticked.read(cx).drawn.is_none() {
                    let now = cx.background_executor().now();
                    ticked.update(cx, |bin, _| bin.drawn = Some(now));
                }
                let (no_folder, there) = (ticked.read(cx).why(), ticked.read(cx).there);
                let (desk, id) = (seen_by.read(cx).desk().clone(), of_seen.clone());
                let check = checkbox("folder-to-bin", "게임 폴더도 휴지통으로 보내기", goes)
                    // Nor before it is known.
                    .disabled(no_folder.is_some() || there.is_none())
                    .on_change(move |on, window, cx| {
                        ticked.update(cx, |bin, cx| bin.tick(on, desk.clone(), id.clone(), cx));
                        window.refresh();
                    });
                // Whole, over as many lines as it takes: it is what goes.
                let path = reveal("take-out-folder-room", path, |path, _, _| {
                    div()
                        .id("take-out-folder")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(path.clone())
                        .pt(size::CONTROL_GAP)
                        .text(text::CONSOLE)
                        .text_color(color::DIM)
                        .child(whole_words(path))
                });
                // Something can begin while the question stands here.
                let why = busy(seen_by.read(cx).shown(), &of_seen).or(no_folder);
                let why = why.map(|why| {
                    let why = caption(said("take-out-not", why));
                    why.pt(size::CONTROL_GAP)
                });
                let only_here = caption(said("take-out-only-here", ONLY_HERE));
                div()
                    .child(only_here.pb(size::CONTENT_GAP))
                    .child(check)
                    .child(path)
                    .children(why)
            })
            .live_action(
                move |cx| {
                    let (goes, is_ready) = (word.read(cx).on, word.read(cx).is_ready());
                    let word = match goes {
                        true => "삭제하고 휴지통으로 보내기",
                        false => DELETE,
                    };
                    let is_free = busy(can.read(cx).shown(), &of_can).is_none();
                    let is_free = is_free && is_ready;
                    (word.into(), is_free)
                },
                BtnStyle::Secondary,
                move |window, cx| {
                    let (bin, seen) = (answer.read(cx).on, answer.read(cx).seen.clone());
                    if bin && seen.is_none() {
                        return false;
                    }
                    let desk = launcher.read(cx).desk().clone();
                    // A game may have come up that is not shown yet. Why it stays is told
                    // once it is.
                    if !desk.take_out(&id, seen) {
                        return false;
                    }
                    // Of the folder the desk tells itself, once it is gone. It does not
                    // come back with the server, so neither is offered.
                    if !bin {
                        let id = id.clone();
                        toast(format!("{} 삭제했습니다", with(&name, "을", "를")))
                            .action("되돌리기", move |_, _| desk.put_back(&id))
                            .show(window, cx);
                    }
                    if window.last_input_was_keyboard() {
                        // Its line and its tile go. After the window for the question, which
                        // gives the focus back to them.
                        let home = home.clone();
                        window.defer(cx, move |window, cx| home.focus(window, cx));
                    }
                    true
                },
            )
            .read_since(move |cx| read.read(cx).read_since(came, cx))
            .open(window, cx);
        self.asks_to_delete = Some((of, question, looks));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_told_in_gigabytes() {
        assert_eq!(
            (gigabytes(8192), gigabytes(1536)),
            ("8 GB".into(), "1.5 GB".into())
        );
    }

    #[test]
    fn an_option_with_a_space_is_shown_as_it_is_typed() {
        let options = ["-Xshare:auto".to_string(), "-Dname=a b".to_string()];
        let typed = as_typed(&options);
        assert_eq!(typed, "-Xshare:auto \"-Dname=a b\"");
        assert_eq!(split_args(&typed).unwrap(), options);
    }

    #[test]
    fn a_folder_of_the_launcher_is_told_without_the_name_of_the_user() {
        let mut of = Of {
            folder: r"C:\Users\hong\AppData\Local\oli-launcher\games\0101-lab".into(),
            ..Of::default()
        };
        assert_eq!(
            shown_folder(&of, Path::new("")),
            r"%LOCALAPPDATA%\oli-launcher\games\0101-lab"
        );
        // In the folder the friend had the launcher put into, it is that one.
        of.folder = r"D:\games\oli launcher\games\0101-lab".into();
        assert_eq!(
            shown_folder(&of, Path::new(r"D:\games\oli launcher")),
            r"D:\games\oli launcher\games\0101-lab"
        );
        of.own.folder = Some(r"D:\games\lab".into());
        assert_eq!(shown_folder(&of, Path::new("")), r"D:\games\lab");
    }
}
