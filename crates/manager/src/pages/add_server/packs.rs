//! "모드팩" of the page for adding a server: finding a pack on Modrinth or
//! taking a file of one, and what is chosen before a server is made of it.
//! What is chosen is kept in [`PackForm`]; this draws it.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, WeakEntity,
    Window, base::Button, div,
};
use mcsm_core::{
    content::modrinth::{Channel, Found, Query, Version, What},
    model::ServerKind,
    packs::Pack,
};
use mcsm_ui::{
    BtnStyle, Chip, IconName, InputState, Rise as _, Surface, arriving, button, card, choice_chips,
    fields::InputEvent,
    focus_mark, icon, reveal, reveal_drawn, segmented, select, text_input,
    tokens::{StyledText as _, color, radius, size, text},
    usable, with_scrollbar,
};

use super::{
    AddServerPage, LOADERS, NO_PICKER, caption, cell, column, description, filled, first_line,
    kind_columns, loader_choice, mode_row, pair, progress, spread, supports_forge, value, warning,
};
use crate::{
    app::{Look, Narrow, PackForm, Page, WAITS, Wanted, kinds_for, numbers},
    eula::eula_dialog,
    pages::{
        content::{
            find::{Filters, Narrowed, Pressed, Results, SearchBox, Searched, Typed, Words},
            web::{self, Chosen, Offer, Web},
        },
        memory::{MemoryField, gigabytes, memory_control},
    },
    shell::{kind_name, line},
};

/// Modrinth's categories of modpacks, as they are called. Those it has beside
/// these are not shown.
pub(crate) const PACK_CATEGORIES: [(&str, &str); 10] = [
    ("adventure", "모험"),
    ("challenging", "도전"),
    ("combat", "전투"),
    ("kitchen-sink", "종합"),
    ("lightweight", "가벼움"),
    ("magic", "마법"),
    ("multiplayer", "멀티플레이"),
    ("optimization", "최적화"),
    ("quests", "퀘스트"),
    ("technology", "기술"),
];

/// The mod loaders a pack is narrowed to, by Modrinth's name and as each is
/// called.
const PACK_LOADERS: [(&str, &str); 4] = [
    ("fabric", "Fabric"),
    ("forge", "Forge"),
    ("neoforge", "NeoForge"),
    ("quilt", "Quilt"),
];

const ANY: &str = "모두";
const NO_MODS: &str =
    "이 파일에는 모드가 들어 있지 않습니다. 서버용 묶음(Server Pack)을 받아 주세요";
const READING: &str = "모드팩 파일을 읽는 중";
const MB: u64 = 1024 * 1024;

/// The finding of packs and the fields of the chosen one, which live as long
/// as the page does.
pub(super) struct PackView {
    search: Entity<SearchBox>,
    loaders: Entity<Filters>,
    categories: Entity<Filters>,
    results: Entity<Results>,
    /// Whether CurseForge is chosen, whose view is in place of the search.
    curseforge: bool,
    /// What CurseForge's side has going, from the first time it is chosen: it
    /// goes on while Modrinth is looked at.
    web: Option<(Entity<Web>, Subscription)>,
    /// The version of the game the search is narrowed to.
    game: Option<String>,
    /// The scroll of the card of what narrows the search.
    narrowing: ScrollHandle,
    /// Of the chosen pack's card of rows.
    scroll: ScrollHandle,
    name: Entity<InputState>,
    /// The form's name that the field was last given or gave.
    shown_name: String,
    memory: Option<MemoryField>,
    back: FocusHandle,
    /// Whether the finding or the chosen pack was drawn last.
    was_chosen: bool,
    /// The dialog of Windows did not open.
    no_picker: bool,
    _told: Vec<Subscription>,
}

impl PackView {
    pub(super) fn new(
        model: &Entity<crate::AppModel>,
        window: &mut Window,
        cx: &mut Context<AddServerPage>,
    ) -> PackView {
        let backend = model.read(cx).backend().clone();
        let search = cx.new(|cx| SearchBox::new("모드팩 이름으로 찾기", window, cx));
        let loaders = cx.new(|_| Filters::titled("pack-loaders", "로더", &PACK_LOADERS));
        let categories = cx.new(|_| Filters::new(&PACK_CATEGORIES));
        let words = Words {
            add: "고르기",
            adding: "",
            added: "",
            icon: None,
        };
        let results = cx.new(|cx| Results::new(backend, words, &PACK_CATEGORIES, "modpack", cx));
        let input = search.read(cx).input();
        results.update(cx, |results, _| results.set_search_box(input));
        let name = cx.new(|cx| InputState::new(window, cx));
        let typed = cx.subscribe(
            &name,
            |page: &mut AddServerPage, name, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let name = name.read(cx).value();
                    let Some(view) = &mut page.packs else {
                        return;
                    };
                    view.shown_name = name.to_string();
                    let form = page.model.read(cx).pack_form().clone();
                    form.update(cx, |form, cx| form.set_name(&name, cx));
                }
            },
        );
        let form = model.read(cx).pack_form().clone();
        let told = vec![
            typed,
            cx.observe(&form, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |page, _, _: &Searched, cx| {
                page.search_packs(cx);
                page.mark_outdated(cx);
            }),
            cx.subscribe(&search, |page, _, _: &Typed, cx| page.mark_outdated(cx)),
            cx.subscribe(&loaders, |page, _, _: &Narrowed, cx| page.search_packs(cx)),
            cx.subscribe(&categories, |page, _, _: &Narrowed, cx| {
                page.search_packs(cx)
            }),
            cx.subscribe(&results, |page, _, pressed: &Pressed, cx| {
                page.choose_pack(&pressed.0, cx);
            }),
        ];
        PackView {
            search,
            loaders,
            categories,
            results,
            curseforge: false,
            web: None,
            game: None,
            narrowing: ScrollHandle::new(),
            scroll: ScrollHandle::new(),
            name,
            shown_name: String::new(),
            memory: None,
            back: cx.focus_handle(),
            was_chosen: false,
            no_picker: false,
            _told: told,
        }
    }
}

/// Where packs are looked for: "Modrinth" or "CurseForge".
fn source_switch(page: WeakEntity<AddServerPage>, curseforge: bool) -> AnyElement {
    segmented(
        "pack-source",
        &["Modrinth", "CurseForge"],
        usize::from(curseforge),
    )
    .name("받는 곳")
    // It stands on the ground of the page.
    .on(Surface::Main)
    .on_select(move |ix, window, cx| {
        let _ = page.update(cx, |page, cx| page.choose_pack_source(ix == 1, window, cx));
    })
    .into_any_element()
}

/// What a result of the narrowed search is for: "Fabric 1.21.1".
fn lead(narrow: &Narrow, hit: &Found) -> Option<String> {
    let loader = hit
        .loaders
        .iter()
        .find(|loader| narrow.loaders.contains(loader))
        .or_else(|| hit.loaders.first())?;
    let loader = PACK_LOADERS.iter().find(|(name, _)| name == loader)?.1;
    let is_release = |game: &&String| game.chars().all(|c| c.is_ascii_digit() || c == '.');
    let game = narrow
        .game
        .as_ref()
        .or_else(|| hit.games.iter().rev().find(is_release))?;
    Some(format!("{loader} {game}"))
}

/// How large a pack is.
fn amount(bytes: u64) -> String {
    let mb = (bytes + MB / 2) / MB;
    if mb >= 1024 {
        format!("{:.1} GB", mb as f64 / 1024.)
    } else {
        format!("{mb} MB")
    }
}

/// The line below the name of the chosen pack.
fn about(pack: &Pack, asked: bool) -> String {
    let what = format!("모드 {}개, {}", pack.mods, amount(pack.bytes));
    match asked {
        true => what,
        false => format!("{} {}, {what}", kind_name(pack.kind), pack.game),
    }
}

/// The versions as the list of them names them.
fn labels(versions: &[Version]) -> Vec<SharedString> {
    let numbers = numbers(versions).into_iter();
    numbers
        .zip(versions)
        .map(|(number, version)| {
            let early = match version.channel {
                Channel::Release => "",
                Channel::Beta => " 베타",
                Channel::Alpha => " 알파",
            };
            format!("{number}{early}").into()
        })
        .collect()
}

impl AddServerPage {
    fn pack_query(&self, cx: &gpui_kit::App) -> Option<(Query, Narrow)> {
        let view = self.packs.as_ref()?;
        let search = view.search.read(cx);
        let loaders = view.loaders.read(cx);
        let categories = view.categories.read(cx);
        let mut without = loaders.without();
        without.extend(categories.without());
        let narrow = Narrow {
            loaders: loaders.with(),
            game: view.game.clone(),
        };
        let query = Query {
            text: search.text().to_string(),
            fit: None,
            what: What::Pack {
                game: narrow.game.clone(),
                loaders: narrow.loaders.clone(),
            },
            with: categories.with(),
            without,
            sort: search.sort(),
            offset: 0,
        };
        Some((query, narrow))
    }

    /// Searches, unless that is what was searched for last.
    fn search_packs(&mut self, cx: &mut Context<Self>) {
        let (Some((query, narrow)), Some(view)) = (self.pack_query(cx), &self.packs) else {
            return;
        };
        view.results.update(cx, |results, cx| {
            results.set_lead(Rc::new(move |hit| lead(&narrow, hit)), cx);
            if results.query() != Some(&query) {
                results.search(query, cx);
            }
        });
        cx.notify();
    }

    /// The list cannot be chosen from while other words stand in the box.
    fn mark_outdated(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &self.packs else {
            return;
        };
        let outdated = view.search.read(cx).outdated(cx);
        view.results
            .update(cx, |results, cx| results.set_outdated(outdated, cx));
    }

    fn choose_pack(&mut self, hit: &Found, cx: &mut Context<Self>) {
        let Some((_, narrow)) = self.pack_query(cx) else {
            return;
        };
        let form = self.model.read(cx).pack_form().clone();
        form.update(cx, |form, cx| form.choose_found(hit, narrow, cx));
    }

    /// Looks for packs on CurseForge, or on Modrinth again.
    fn choose_pack_source(
        &mut self,
        curseforge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.model.read(cx).backend().clone();
        let Some(view) = &mut self.packs else {
            return;
        };
        if curseforge == view.curseforge {
            return;
        }
        view.curseforge = curseforge;
        if curseforge && view.web.is_none() {
            let offer = Offer {
                take: "고르기",
                sign: None,
                sizes: true,
                pad: (size::PACK_WEB_PAD_X, size::PACK_WEB_PAD_Y),
            };
            let web = cx.new(|cx| Web::new(backend, web::address(None), offer, window, cx));
            // The way a file of the user's own takes.
            let chosen = cx.subscribe(&web, |page, _, chosen: &Chosen, cx| {
                let form = page.model.read(cx).pack_form().clone();
                form.update(cx, |form, cx| form.choose_file(chosen.0.path.clone(), cx));
            });
            view.web = Some((web, chosen));
        } else if let (true, Some((web, _))) = (curseforge, &view.web) {
            // What is gone meanwhile has no card.
            web.update(cx, |web, cx| web.look(cx));
        }
        cx.notify();
    }

    fn focus_pack_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.packs else {
            return;
        };
        match view.web.as_ref().filter(|_| view.curseforge) {
            Some((web, _)) => web.update(cx, |web, cx| web.focus(window, cx)),
            None => view
                .search
                .update(cx, |search, cx| search.focus(window, cx)),
        }
    }

    /// The watching of the downloads folder goes on behind the form of a chosen
    /// pack, which may ask for another file. It ends, and nothing is kept of
    /// what came, once a server is being made or the way of adding or the page
    /// is another.
    pub(super) fn settle_pack_web(&mut self, cx: &mut Context<Self>) {
        let web = self.packs.as_ref().and_then(|view| view.web.as_ref());
        let Some(web) = web.map(|(web, _)| web.clone()) else {
            return;
        };
        let model = self.model.read(cx);
        let form = model.pack_form().read(cx);
        let away =
            model.page() != Page::AddServer || model.watching().is_some() || !form.is_front();
        if away {
            web.update(cx, |web, cx| web.leave(cx));
        }
    }

    fn pick_pack_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let form = self.model.read(cx).pack_form().clone();
        let asked = form.read(cx).asked();
        cx.spawn_in(window, async move |page, cx| {
            let paths = paths.await;
            let _ = page.update(cx, |page, cx| {
                let Some(view) = &mut page.packs else {
                    return;
                };
                view.no_picker = false;
                match paths {
                    Ok(Ok(Some(mut paths))) => {
                        // The user turned elsewhere while the dialog was open.
                        let read = form.read(cx);
                        let waited_for = read.asked() == asked && read.is_front();
                        if waited_for && let Some(file) = paths.pop() {
                            form.update(cx, |form, cx| form.choose_file(file, cx));
                        }
                    }
                    Ok(Err(_)) => {
                        // Its text can name a folder of the user.
                        tracing::warn!("cannot open the dialog for files");
                        view.no_picker = true;
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The page while "모드팩" is in front and no job is watched.
    pub(super) fn packs_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.packs.is_none() {
            let view = PackView::new(&self.model, window, cx);
            self.packs = Some(view);
            self.search_packs(cx);
        }
        if self.model.update(cx, |model, _| model.take_pack_web_demo()) {
            self.choose_pack_source(true, window, cx);
            let web = self.packs.as_ref().and_then(|view| view.web.as_ref());
            if let Some((web, _)) = web {
                web.update(cx, |web, cx| web.watch(cx));
            }
        }
        let form = self.model.read(cx).pack_form().clone();
        let chosen = form.read(cx).chosen().is_some();
        let Some(view) = &mut self.packs else {
            return div().into_any_element();
        };
        if view.was_chosen != chosen {
            view.was_chosen = chosen;
            // What had the focus is not there any more.
            if chosen {
                view.back.focus(window, cx);
                view.scroll = ScrollHandle::new();
                view.memory = None;
            } else {
                self.focus_pack_finding(window, cx);
                // The list is shown again: what is gone is not on it.
                if let Some((web, _)) = self.packs.as_ref().and_then(|view| view.web.as_ref()) {
                    web.update(cx, |web, cx| web.look(cx));
                }
            }
        }
        if chosen {
            self.chosen_view(&form, window, cx)
        } else {
            self.finding_view(window, cx)
        }
    }

    fn finding_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let failed = progress::failed_note(self, cx);
        let Some(view) = &self.packs else {
            return div().into_any_element();
        };
        let curseforge = view.curseforge;
        // What is below the head comes up also when the other source is chosen.
        let source = arriving("pack-source", curseforge, window, cx);
        let arrived = self.arrived.min(source);
        let body = match view.web.as_ref().filter(|_| curseforge) {
            Some((web, _)) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(div().flex_1().min_h_0().child(web.clone())),
            None => self.narrowed_view(view, cx),
        };
        let pick = button("pack-file", "파일로 만들기", BtnStyle::Secondary)
            .icon(IconName::Upload)
            .on_click(cx.listener(|page, _, window, cx| page.pick_pack_file(window, cx)));
        let note = reveal("no-picker", view.no_picker.then_some(()), |(), _, _| {
            warning("no-picker", NO_PICKER)
        });
        // Where the page of contents has it, and not moved by being pressed.
        let end = div()
            .flex()
            .items_center()
            .gap(size::CONTENT_GAP)
            .child(pick)
            .child(source_switch(cx.entity().downgrade(), curseforge));
        let top = self.mode_line(Some(end.into_any_element()), window, cx);
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(top)
            .child(failed)
            .child(note)
            .child(body.risen(arrived, size::ARRIVE))
            .into_any_element()
    }

    /// The search of Modrinth, with what narrows it at its left.
    fn narrowed_view(&self, view: &PackView, cx: &mut Context<Self>) -> gpui_kit::Div {
        let games: Vec<String> = self
            .model
            .read(cx)
            .backend()
            .versions(ServerKind::Vanilla, None)
            .items
            .into_iter()
            .filter(|version| version.stable)
            .map(|version| version.id)
            .collect();
        let mut options: Vec<SharedString> = vec![ANY.into()];
        options.extend(games.iter().cloned().map(SharedString::from));
        let selected = match &view.game {
            None => Some(0),
            Some(game) => games.iter().position(|g| g == game).map(|at| at + 1),
        };
        let page = cx.entity().downgrade();
        let game = select("pack-game", "버전", &options, selected, Surface::Card).on_select(
            move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some(view) = &mut page.packs {
                        view.game = ix.checked_sub(1).and_then(|at| games.get(at).cloned());
                    }
                    page.search_packs(cx);
                });
            },
        );
        let narrowing = card()
            .id("pack-filters")
            .test_support()
            .flex_1()
            .min_h_0()
            .p(size::FOUND_PAD)
            .pr(size::BAR_ROOM)
            .overflow_y_scroll()
            .track_scroll(&view.narrowing)
            // The list below is named by it: it is not said twice.
            .child(
                div()
                    .mb(size::CONTROL_GAP)
                    .text(text::HEADING)
                    .child("버전"),
            )
            .child(game)
            .child(view.loaders.clone())
            .child(view.categories.clone());
        let narrowing = with_scrollbar(
            narrowing,
            "pack-filters-bar",
            &view.narrowing,
            // An inset would draw a bar also where everything fits.
            Pixels::ZERO,
        )
        .flex_none()
        .w(size::FOUND_FILTERS)
        .h_full();
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(size::FOUND_GAP)
            .child(narrowing)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap(size::CONTENT_GAP)
                    .child(view.search.clone())
                    .child(div().flex_1().min_h_0().child(view.results.clone())),
            )
    }

    /// The fields of the chosen pack, put into the controls that keep a value
    /// of their own.
    fn fill_pack(&mut self, form: &Entity<PackForm>, window: &mut Window, cx: &mut Context<Self>) {
        let read = form.read(cx);
        let name = read.name();
        let memory = read.memory().zip(read.memory_total());
        let Some(view) = &mut self.packs else {
            return;
        };
        if view.shown_name != name {
            view.shown_name = name.clone();
            view.name
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        if let Some((memory, total)) = memory {
            MemoryField::fill(
                &mut view.memory,
                memory,
                total,
                window,
                cx,
                |page: &mut Self, mb, cx| {
                    let form = page.model.read(cx).pack_form().clone();
                    form.update(cx, |form, cx| form.set_memory(mb, cx));
                },
            );
        }
    }

    fn chosen_view(
        &mut self,
        form: &Entity<PackForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.fill_pack(form, window, cx);
        if let Some(scroll) = self.packs.as_ref().map(|view| view.scroll.clone()) {
            self.follow_focus(scroll, window, cx);
        }
        let failed = progress::failed_note(self, cx);
        let arrived = self.arrived;
        let Some(view) = &self.packs else {
            return div().into_any_element();
        };
        let read = form.read(cx);
        let Some(chosen) = read.chosen() else {
            return div().into_any_element();
        };
        let back_focus = view.back.clone();
        let leave = form.clone();
        let back = Button::new("pack-back")
            .track_focus(&back_focus)
            .accessibility_label("목록으로")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(size::CONTROL)
            .px(size::CONTROL_GAP)
            .gap(size::CONTROL_GAP)
            .rounded(radius::CONTROL)
            .text(text::HEADING)
            .cursor_pointer()
            .hover(|style| style.bg(color::CARD))
            .child(icon(IconName::ArrowLeft, size::NAV_ICON, color::TEXT))
            .child("모드팩으로 만들기")
            .children(focus_mark(&back_focus, radius::CONTROL, window))
            .on_click(move |_, _, cx| leave.update(cx, |form, cx| form.leave(cx)));

        let letter: SharedString = chosen
            .title
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();
        let tile = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(size::PACK_TILE)
            .rounded(radius::SERVER)
            .bg(color::tile_of(&chosen.title))
            .text(text::NUMBER)
            .text_color(color::NAV)
            .child(letter);
        let said: AnyElement = match &chosen.look {
            Look::Looking => div()
                .text_color(color::DIM)
                .child(line("pack-about", READING))
                .into_any_element(),
            Look::Read(pack, asked) => div()
                .text_color(color::DIM)
                .child(line("pack-about", about(pack, *asked)))
                .into_any_element(),
            Look::NoMods => div()
                .text_color(color::WAIT)
                .child(line("pack-about", NO_MODS))
                .into_any_element(),
            Look::Failed(why) => div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_color(color::FAIL)
                        .child(line("pack-about", why.what.clone())),
                )
                .child(
                    div()
                        .text_color(color::DIM)
                        .child(line("pack-about-fix", why.fix.clone())),
                )
                .into_any_element(),
        };
        let title = match &chosen.look {
            Look::Read(pack, _) if chosen.project().is_none() => pack.name.clone(),
            _ => chosen.title.clone(),
        };
        // While there are no rows yet, or none to come, the card below says
        // why; with them it is said beside the pack.
        let has_rows = !chosen.versions.is_empty() || chosen.pack().is_some();
        let (beside, within) = if has_rows {
            (Some(said), None)
        } else {
            (None, Some(said))
        };
        let head = card()
            .id("pack-head")
            .test_support()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::FOUND_GAP)
            .px(size::FORM_PAD_X)
            .py(size::FOUND_PAD)
            .mb(size::CARD_GAP)
            .child(tile)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text(text::HEADING)
                            .truncate()
                            .child(line("pack-title", title)),
                    )
                    .children(beside),
            );

        let can = read.request().is_some();
        // The card stands from the start; its lines come into it.
        let came = arriving("pack-rows", has_rows, window, cx);
        let rows = self.pack_rows(form, came, window, cx);
        let read = form.read(cx);
        let Some(chosen) = read.chosen() else {
            return div().into_any_element();
        };
        let ground = card()
            .id("pack-form")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .px(size::FORM_PAD_X)
            .py(size::FORM_PAD_Y);
        let below = match rows {
            Some(rows) => {
                let view = self.packs.as_ref().expect("made above");
                let list = ground
                    .overflow_y_scroll()
                    .track_scroll(&view.scroll)
                    .children(rows);
                with_scrollbar(filled(list), "pack-form-bar", &view.scroll, Pixels::ZERO)
                    .flex_1()
                    .risen(arrived, size::ARRIVE)
                    .into_any_element()
            }
            None => ground
                .items_center()
                .justify_center()
                .children(within)
                .risen(arrived, size::ARRIVE)
                .into_any_element(),
        };
        // Nothing can be made before the pack is read.
        let refused = read
            .refused()
            .map(|why| format!("{} {}", why.what, why.fix));
        let waits = self.model.read(cx).asks_rights(&Wanted::PackServer);
        let make = chosen.pack().is_some().then(|| {
            let form = form.clone();
            let model = self.model.clone();
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_end()
                .gap(size::FORM_BAR_ABOVE)
                .mt(size::FORM_BAR_ABOVE)
                // What kept the last press from doing anything.
                .child(div().flex_1().min_w_0().children(
                    refused.map(|said| caption("rights-refused", said).text_color(color::FAIL)),
                ))
                .child(
                    button("pack-make", "서버 만들기", BtnStyle::Primary)
                        .disabled(!can)
                        .turns(waits, WAITS)
                        .on_click(move |_, window, cx| {
                            let read = form.read(cx);
                            let Some((request, draft)) = read.request().zip(read.chosen().cloned())
                            else {
                                return;
                            };
                            // A second press before the dialog is drawn finds it open.
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            let asked = RefCell::new(Some((request, draft)));
                            let model = model.clone();
                            let cancelled = model.clone();
                            eula_dialog()
                                .on_cancel(move |_, cx| cancelled.update(cx, |_, cx| cx.notify()))
                                .consent("동의하고 만들기", move |_, cx| {
                                    if model.read(cx).quitting() {
                                        return;
                                    }
                                    // Taken out, so that it is asked for once.
                                    let Some((mut request, draft)) = asked.borrow_mut().take()
                                    else {
                                        return;
                                    };
                                    request.eula_accepted = true;
                                    model.update(cx, |model, cx| {
                                        model.make_pack_server(request, draft, cx);
                                    });
                                })
                                .open(window, cx);
                        }),
                )
        });
        // Where the row of ways stands on the other steps, and as high.
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .mb(size::CARD_GAP)
            .child(back);
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(failed)
            .child(head.risen(arrived, size::ARRIVE))
            .child(below)
            .children(make)
            .into_any_element()
    }

    /// The rows of the card: none until the pack is read.
    fn pack_rows(
        &self,
        form: &Entity<PackForm>,
        came: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<AnyElement>> {
        let view = self.packs.as_ref()?;
        let read = form.read(cx);
        let chosen = read.chosen()?;
        let pack = chosen.pack();
        // What it is for is read anew with another version, so nothing of it is
        // chosen meanwhile.
        let known = matches!(chosen.look, Look::Read(..));
        // The version can be chosen also while another is read.
        let version = (!chosen.versions.is_empty()).then(|| {
            let options = labels(&chosen.versions);
            let to = form.clone();
            let control = column().child(
                select(
                    "pack-version",
                    "모드팩 버전",
                    &options,
                    chosen.version,
                    Surface::Card,
                )
                .on_select(move |ix, _, cx| to.update(cx, |form, cx| form.choose_version(ix, cx))),
            );
            cell("모드팩 버전", None, control)
        });
        if version.is_none() && pack.is_none() {
            return None;
        }
        let own = pack
            .filter(|_| chosen.project().is_none())
            .and_then(|(pack, _)| pack.version.clone());
        let has_version = !chosen.versions.is_empty() || own.is_some();
        let own = own.map(|version| {
            let shown = first_line().child(value("pack-version-of", version));
            let control = column().child(shown);
            cell("모드팩 버전", None, control)
        });
        let asked = pack.filter(|(_, asked)| *asked);
        let has_kind = asked.is_some();
        let kind = asked.map(|(pack, _)| self.pack_kind_row(form, pack, cx));
        let has_loader = asked.is_some() && read.kind() == Some(ServerKind::Arclight);
        let loader = has_loader.then(|| {
            let loader = read.loader()?;
            LOADERS.iter().position(|l| *l == loader)
        });
        let to = form.clone();
        let loader = reveal("pack-loader-row", loader, move |selected, _, _| {
            let loaders = loader_choice("pack-loader", selected, move |ix, cx| {
                to.update(cx, |form, cx| form.set_loader(LOADERS[ix], cx));
            });
            cell("모드 로더", None, column().child(loaders))
        });
        let game = asked.map(|_| {
            let games = read.games();
            let selected = read
                .game()
                .and_then(|game| games.iter().position(|g| *g == game));
            let options: Vec<SharedString> = games.iter().cloned().map(Into::into).collect();
            let to = form.clone();
            let control = column().child(
                select("pack-kind-game", "버전", &options, selected, Surface::Card).on_select(
                    move |ix, _, cx| {
                        let game = games[ix].clone();
                        to.update(cx, |form, cx| form.set_game(game, cx));
                    },
                ),
            );
            cell("버전", None, control)
        });
        let name = pack.map(|_| {
            let field = text_input(&view.name, "이름", Surface::Card);
            let field = match read.name_error() {
                Some(error) => field.invalid(error),
                None => field,
            };
            cell("이름", None, column().child(field))
        });
        let memory = pack.map(|_| {
            let total = read.memory_total();
            let note = total.map(|total| {
                let said = format!("이 PC는 {}입니다", gigabytes(total));
                caption("pc-memory", said).into_any_element()
            });
            let control =
                memory_control("메모리", view.memory.as_ref(), read.memory(), total, None);
            cell("메모리", note, control.w_full())
        });
        let row = |id, row| reveal_drawn(id, row).into_any_element();
        let (kind, game) = (row("pack-kind-row", kind), row("pack-game-row", game));
        let mut of_pack = |id: &'static str, row: AnyElement| {
            usable(id, known, row, window, cx).into_any_element()
        };
        let kind = of_pack("pack-kind", kind);
        let loader = of_pack("pack-loader-of", loader.into_any_element());
        let game = of_pack("pack-game", game);
        // What the pack is for stands over both columns. Below it, at the left
        // its version, at the right the name. Under them the version of the
        // game where that is asked and the memory, which else stands at the
        // left, in the place of the version if the pack names none.
        let version = div()
            .child(row("pack-version-row", version))
            .child(row("pack-own-row", own));
        let name = div().child(row("pack-name-row", name));
        let memory = div().child(row("pack-memory-row", memory));
        let (first, second) = if has_kind {
            (pair(version, name), Some(pair(div().child(game), memory)))
        } else if has_version {
            (pair(version, name), Some(pair(memory, div())))
        } else {
            (pair(memory.child(version), name), None)
        };
        let lines = [
            (has_kind, kind),
            (has_loader, loader),
            (true, first.into_any_element()),
            (
                second.is_some(),
                second.unwrap_or_else(div).into_any_element(),
            ),
        ];
        // Each in a place that knows when the keyboard is in it, with the room
        // above it, as the lines of the other form are.
        let mut rows = Vec::new();
        let mut above = false;
        for (at, ((there, line), focus)) in lines.into_iter().zip(&self.rows).enumerate() {
            rows.push(spread(("pack-room", at), there && above).into_any_element());
            let line = div().track_focus(focus).child(line);
            rows.push(line.risen(came, size::ARRIVE).into_any_element());
            above |= there;
        }
        Some(rows)
    }

    fn pack_kind_row(
        &self,
        form: &Entity<PackForm>,
        pack: &Pack,
        cx: &Context<Self>,
    ) -> gpui_kit::Div {
        let kind = form.read(cx).kind();
        let kinds = kinds_for(pack);
        let chips = kinds
            .iter()
            .map(|kind| Chip::new(kind_name(*kind)).description(description(*kind)))
            .collect();
        let selected = kind.and_then(|kind| kinds.iter().position(|k| *k == kind));
        let to = form.clone();
        let chips = choice_chips("pack-kinds", chips, selected)
            .cells(kind_columns(kinds.len(), self.room))
            .name("종류");
        let control = column()
            .child(chips.on_select(move |ix, _, cx| {
                to.update(cx, |form, cx| form.set_kind(kinds[ix], cx));
            }))
            .child(supports_forge("pack-forge", kind));
        cell("종류", None, control)
    }

    /// The ways of adding a server, with `end` at the right of them.
    fn mode_line(
        &self,
        end: Option<AnyElement>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        mode_row(&self.model, &self.form, cx).children(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_told_in_the_unit_that_fits() {
        assert_eq!(amount(126 * MB), "126 MB");
        assert_eq!(amount(1024 * MB + 200 * MB), "1.2 GB");
    }

    #[test]
    fn a_result_says_what_it_is_for_as_the_search_was_narrowed() {
        let hit = Found {
            project: "p".to_string(),
            slug: "p".to_string(),
            title: "P".to_string(),
            author: "a".to_string(),
            description: String::new(),
            categories: Vec::new(),
            loaders: vec!["forge".to_string(), "fabric".to_string()],
            games: vec![
                "1.20.1".to_string(),
                "1.21.1".to_string(),
                "24w14a".to_string(),
            ],
            downloads: 0,
            modified: std::time::SystemTime::now(),
            icon: None,
        };
        let any = Narrow::default();
        assert_eq!(lead(&any, &hit).as_deref(), Some("Forge 1.21.1"));
        let narrowed = Narrow {
            loaders: vec!["fabric".to_string()],
            game: Some("1.20.1".to_string()),
        };
        assert_eq!(lead(&narrowed, &hit).as_deref(), Some("Fabric 1.20.1"));
    }

    #[test]
    fn versions_of_one_number_say_what_each_is_for() {
        let version = |number: &str, loader: &str, game: &str| Version {
            id: format!("{number}-{loader}"),
            project: "p".to_string(),
            number: number.to_string(),
            channel: Channel::Release,
            published: std::time::SystemTime::now(),
            games: vec![game.to_string()],
            loaders: vec![loader.to_string()],
            environment: None,
            needs: Vec::new(),
            files: Vec::new(),
        };
        let listed = [
            version("2.0", "fabric", "1.21.1"),
            version("2.0", "forge", "1.20.1"),
            version("1.0", "fabric", "1.20.1"),
        ];
        assert_eq!(
            labels(&listed),
            ["2.0 (Fabric 1.21.1)", "2.0 (Forge 1.20.1)", "1.0"]
        );
    }
}
