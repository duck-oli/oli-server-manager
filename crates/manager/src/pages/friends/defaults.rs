//! The tab of what a friend's game starts with: the mod loader, and the memory
//! and the options of Java that the host recommends. Each is saved as it is
//! changed, one writing at a time.

use std::collections::HashMap;

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, component::input::InputEvent, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    friends::{Defaults, options_not_sent},
    model::ServerKind,
};
use mcsm_link::{Loader, LoaderKind};
use mcsm_ui::{
    InputState, SliderState, Surface, card,
    controls::SliderEvent,
    reveal, select, slider, text_input, tip,
    tokens::{StyledText as _, color, size, text as style},
};

use super::FriendsPage;
use crate::{
    messages::{explain, kind_of},
    pages::{memory::gigabytes, nothing_yet},
    shell::line,
};

/// The memory that can be recommended, in steps of a gigabyte.
const LEAST: u32 = 2048;
const MOST: u32 = 12288;
const STEP: u32 = 1024;

pub(super) struct Card {
    jvm: Entity<InputState>,
    memory: Entity<SliderState>,
    /// What the slider was last set to, and the most it goes to.
    set: (u32, u32),
    /// What is chosen now, ahead of what was last read while it is written.
    chosen: Option<Defaults>,
    /// What waits to be written, by server, and what is being written, of
    /// which server. Both stay when another server is shown.
    waiting: HashMap<String, Defaults>,
    writing: Option<(String, Defaults)>,
    /// The builds that were asked for, and the reading of them.
    asked: Option<(LoaderKind, String)>,
    reading: Option<Task<()>>,
    _heard: [Subscription; 2],
}

impl Card {
    pub(super) fn new(window: &mut Window, cx: &mut Context<FriendsPage>) -> Self {
        let jvm = cx.new(|cx| InputState::new(window, cx));
        let memory = cx.new(|_| {
            SliderState::new()
                .min(LEAST as f32)
                .max(MOST as f32)
                .step(STEP as f32)
        });
        let typed = cx.subscribe(&jvm, |page, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let jvm = input.read(cx).value().to_string();
                page.set_defaults(cx, |defaults| defaults.jvm = jvm);
            }
        });
        let moved = cx.subscribe(&memory, |page, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            let mb = value.end().round() as u32;
            page.defaults.set.0 = mb;
            page.set_defaults(cx, |defaults| defaults.memory_mb = Some(mb));
        });
        Card {
            jvm,
            memory,
            set: (0, MOST),
            chosen: None,
            waiting: HashMap::new(),
            writing: None,
            asked: None,
            reading: None,
            _heard: [typed, moved],
        }
    }

    /// Another server is shown.
    pub(super) fn forget(&mut self) {
        self.chosen = None;
        self.set.0 = 0;
        self.asked = None;
        self.reading = None;
    }
}

/// The server kind whose builds are those of a mod loader.
fn builds_of(loader: LoaderKind) -> ServerKind {
    match loader {
        LoaderKind::Fabric => ServerKind::Fabric,
        LoaderKind::Quilt => ServerKind::Quilt,
        LoaderKind::Forge => ServerKind::Forge,
        LoaderKind::NeoForge => ServerKind::NeoForge,
    }
}

fn loader_name(loader: LoaderKind) -> &'static str {
    match loader {
        LoaderKind::Fabric => "Fabric",
        LoaderKind::Quilt => "Quilt",
        LoaderKind::Forge => "Forge",
        LoaderKind::NeoForge => "NeoForge",
    }
}

impl FriendsPage {
    /// Puts what was read into the fields, or what is on its way to the disk for
    /// this server, which is newer.
    pub(super) fn fill_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choices) = self.choices() else {
            return;
        };
        let (read, loader) = (choices.defaults.clone(), choices.loader.clone());
        let Some(server) = &self.server else {
            return;
        };
        let writing = self.defaults.writing.as_ref();
        let writing = writing.filter(|(of, _)| of == server).map(|(_, one)| one);
        let ahead = self.defaults.waiting.get(server).or(writing);
        let defaults = ahead.cloned().unwrap_or(read);
        let memory = defaults
            .memory_mb
            .or_else(|| self.sent().map(|sent| sent.pack.memory_mb));
        self.defaults.chosen = Some(defaults.clone());
        let card = &mut self.defaults;
        if card.jvm.read(cx).value() != defaults.jvm.as_str() {
            let jvm = defaults.jvm;
            card.jvm
                .update(cx, |input, cx| input.set_value(jvm, window, cx));
        }
        if let Some(memory) = memory
            && card.set.0 != memory
        {
            card.set.0 = memory;
            // One recommended from elsewhere stays in reach.
            let most = MOST.max(memory);
            card.memory.update(cx, |state, cx| {
                if most != card.set.1 {
                    *state = SliderState::new()
                        .min(LEAST as f32)
                        .max(most as f32)
                        .step(STEP as f32);
                }
                state.set_value(memory as f32, window, cx);
            });
            card.set.1 = most;
        }
        if let Some(loader) = loader {
            self.read_builds(&loader, cx);
        }
    }

    /// Asks for the builds of the loader, where they were never read.
    fn read_builds(&mut self, loader: &Loader, cx: &mut Context<Self>) {
        let Some(game) = self.game(cx) else {
            return;
        };
        let key = (loader.kind, game.clone());
        if self.defaults.asked.as_ref() == Some(&key) {
            return;
        }
        self.defaults.asked = Some(key);
        let backend = self.model.read(cx).backend().clone();
        if backend
            .builds(builds_of(loader.kind), None, &game)
            .is_some()
        {
            return;
        }
        let read = backend.refresh_builds(builds_of(loader.kind), None, &game);
        self.defaults.reading = Some(cx.spawn(async move |page, cx| {
            if let Err(error) = read.await {
                tracing::warn!(kind = kind_of(&error), "cannot read the builds");
            }
            let _ = page.update(cx, |_, cx| cx.notify());
        }));
    }

    fn game(&self, cx: &gpui_kit::App) -> Option<String> {
        let server = self.server.as_ref()?;
        let model = self.model.read(cx);
        let item = model.servers().iter().find(|item| &item.id == server)?;
        Some(item.view()?.config.game.clone())
    }

    /// Changes one of the defaults and writes them.
    fn set_defaults(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Defaults)) {
        let Some(mut defaults) = self.defaults.chosen.clone() else {
            return;
        };
        change(&mut defaults);
        if self.defaults.chosen.as_ref() == Some(&defaults) {
            return;
        }
        self.defaults.chosen = Some(defaults.clone());
        if let Some(server) = self.server.clone() {
            self.defaults.waiting.insert(server, defaults);
        }
        self.write_defaults(cx);
        cx.notify();
    }

    /// Writes what waits, unless something is being written: that is followed by
    /// it.
    fn write_defaults(&mut self, cx: &mut Context<Self>) {
        if self.defaults.writing.is_some() {
            return;
        }
        let Some(server) = self.defaults.waiting.keys().next().cloned() else {
            return;
        };
        let Some(defaults) = self.defaults.waiting.remove(&server) else {
            return;
        };
        self.defaults.writing = Some((server.clone(), defaults.clone()));
        let made = self
            .model
            .read(cx)
            .backend()
            .set_friends_defaults(&server, defaults);
        cx.spawn(async move |page, cx| {
            let made = made.await;
            let _ = page.update(cx, |page, cx| {
                page.defaults.writing = None;
                if let Err(error) = made {
                    tracing::warn!(kind = kind_of(&error), "cannot save the defaults");
                    let notice = explain(&error);
                    page.model.update(cx, |model, cx| {
                        model.fail("저장하지 못했습니다", vec![notice], cx);
                    });
                }
                page.write_defaults(cx);
            });
        })
        .detach();
    }

    pub(super) fn defaults_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(choices), Some(chosen), true) = (
            self.choices(),
            self.defaults.chosen.as_ref(),
            // Not known before the list is read, where none was chosen.
            self.defaults.set.0 > 0,
        ) else {
            return nothing_yet("friends-wait", "파일을 확인하는 중", []).into_any_element();
        };
        // Each control is read by the words beside it, which are not said twice.
        let row = |name: &'static str| {
            div()
                .flex()
                .items_center()
                .min_h(size::FRIENDS_INVITE)
                .py(size::CONTROL_GAP)
                .gap(size::CARD_GAP)
                .child(div().flex_1().min_w_0().text(style::LABEL).child(name))
        };
        let memory = self.defaults.set.0;
        let refused = options_not_sent(&chosen.jvm);
        let refused =
            (!refused.is_empty()).then(|| format!("보내지 않는 옵션: {}", refused.join(", ")));
        // One line, cut at its end, and whole under the mouse.
        let not_sent = reveal("friends-jvm-not-sent", refused, |words, _, _| {
            let words = SharedString::from(words);
            let whole = words.clone();
            div()
                .flex()
                .justify_end()
                .min_w_0()
                .pb(size::CONTROL_GAP)
                .text(style::CAPTION)
                .text_color(color::WAIT)
                .child(
                    div()
                        .id("friends-jvm-unsent-tip")
                        .min_w_0()
                        .truncate()
                        .tooltip(move |window, cx| tip(whole.clone(), window, cx))
                        .child(line("friends-jvm-unsent", words)),
                )
        });
        card()
            .flex()
            .flex_col()
            .flex_none()
            .px(size::CONTENT_CARD_PAD_LEFT)
            .py(size::CONTROL_GAP)
            .when_some(choices.loader.as_ref(), |this, loader| {
                this.child(
                    row("모드 로더").child(
                        div()
                            .w(size::FORM_CONTROL)
                            .flex_none()
                            .child(self.loader_select(loader, chosen, cx)),
                    ),
                )
            })
            .child(
                row("추천 메모리").child(
                    div()
                        .w(size::FORM_CONTROL)
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(size::FORM_GAP)
                        .child(
                            div()
                                .flex_1()
                                .child(slider(&self.defaults.memory, "추천 메모리")),
                        )
                        .child(
                            div()
                                .w(size::SLIDER_VALUE)
                                .flex_none()
                                .flex()
                                .justify_end()
                                .tabular()
                                .child(line("friends-memory", gigabytes(memory))),
                        ),
                ),
            )
            .child(
                row("추천 JVM 옵션").child(
                    div().w(size::FORM_CONTROL).flex_none().child(
                        text_input(&self.defaults.jvm, "추천 JVM 옵션", Surface::Card).mono(),
                    ),
                ),
            )
            .child(not_sent)
            .text_color(color::TEXT)
            .into_any_element()
    }

    /// The versions of the loader: that of the server first taken, and another
    /// where the host chooses one.
    fn loader_select(
        &self,
        loader: &Loader,
        chosen: &Defaults,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let game = self.game(cx).unwrap_or_default();
        let backend = self.model.read(cx).backend();
        let builds = backend.builds(builds_of(loader.kind), None, &game);
        let mut versions: Vec<String> = builds
            .map(|builds| builds.items.into_iter().map(|build| build.id).collect())
            .unwrap_or_default();
        // What a friend gets now is in the list, also while that is not read.
        let now = chosen.loader.clone().or_else(|| loader.version.clone());
        if let Some(now) = &now
            && !versions.contains(now)
        {
            versions.insert(0, now.clone());
        }
        let name = loader_name(loader.kind);
        let words: Vec<SharedString> = versions
            .iter()
            .map(|version| format!("{name} {version}").into())
            .collect();
        let at = match &now {
            Some(now) => versions.iter().position(|version| version == now),
            None => (!versions.is_empty()).then_some(0),
        };
        let server = self.server_build(cx);
        let page = cx.entity().downgrade();
        select("friends-loader", "모드 로더", &words, at, Surface::Card)
            .on_select(move |ix, _, cx| {
                let Some(version) = versions.get(ix).cloned() else {
                    return;
                };
                // That of the server is followed, and not kept.
                let own = (server.as_ref() != Some(&version)).then_some(version);
                let _ = page.update(cx, |page, cx| {
                    page.set_defaults(cx, |defaults| defaults.loader = own);
                });
            })
            .into_any_element()
    }

    /// The build the server runs, where that is one of its mod loader.
    fn server_build(&self, cx: &gpui_kit::App) -> Option<String> {
        let server = self.server.as_ref()?;
        let model = self.model.read(cx);
        let item = model.servers().iter().find(|item| &item.id == server)?;
        let config = &item.view()?.config;
        (config.kind != ServerKind::Arclight).then(|| config.build.clone())
    }
}
