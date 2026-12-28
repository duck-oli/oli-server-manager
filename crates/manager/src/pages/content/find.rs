//! Finding on Modrinth: the box a name is typed into, the categories that
//! narrow the search, and what was found. None of the three knows of a server,
//! so the screen of modpacks can use them as the page of contents does, whose
//! own part is at the end.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Image,
    ImageFormat, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    ParentElement as _, Pixels, Render, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Task,
    TestSupportExt as _, Toggled, UniformListScrollHandle, Window, base::Button,
    component::input::InputEvent, div, img, prelude::FluentBuilder as _, uniform_list,
};
use mcsm_core::{
    Error,
    content::{
        Edit, Kind, fit,
        modrinth::{Found, Query, Sort, What},
    },
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Surface, button, card, checkbox, focus_mark, icon, keyed_focus,
    select, spinner, text_input,
    tokens::{StyledText as _, color, radius, size, text as style},
    with_scrollbar,
};

use super::{ContentPage, Said, text};
use crate::{
    backend::Backend,
    messages::{Notice, kind_of},
    pages::{object, toward},
    shell::{kind_name, line},
};

/// Modrinth's categories of mods, plugins and data packs, as they are called.
/// Those it has beside these are not shown.
pub(crate) const CONTENT_CATEGORIES: [(&str, &str); 18] = [
    ("adventure", "모험"),
    ("decoration", "장식"),
    ("economy", "경제"),
    ("equipment", "장비"),
    ("food", "음식"),
    ("game-mechanics", "게임 규칙"),
    ("library", "라이브러리"),
    ("magic", "마법"),
    ("management", "관리"),
    ("minigame", "미니게임"),
    ("mobs", "몹"),
    ("optimization", "최적화"),
    ("social", "소통"),
    ("storage", "저장"),
    ("technology", "기술"),
    ("transportation", "이동"),
    ("utility", "편의"),
    ("worldgen", "월드 생성"),
];
const SORTS: [(Sort, &str); 3] = [
    (Sort::Relevance, "관련도순"),
    (Sort::Downloads, "다운로드순"),
    (Sort::Updated, "최근 수정순"),
];
/// How long after the last letter the search is made.
const AFTER_TYPING: Duration = Duration::from_millis(300);
/// After how long a question that was one too many is asked once more.
const AGAIN_AFTER: Duration = Duration::from_secs(3);
/// How many results one page of a search passes over.
const PAGE: u32 = 20;
/// How many pictures are fetched at once.
const PICTURES: usize = 4;

/// The box a name is typed into, with the order beside it. It tells
/// [`Searched`] a moment after the last letter, and right away of another order.
pub(crate) struct SearchBox {
    input: Entity<InputState>,
    name: SharedString,
    text: String,
    sort: Sort,
    typing: Option<Task<()>>,
    _typed: Subscription,
}

pub(crate) struct Searched;

impl EventEmitter<Searched> for SearchBox {}

impl SearchBox {
    /// `name` stands in the empty box and is what it is read as.
    pub(crate) fn new(
        name: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = name.into();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(name.clone()));
        let typed = cx.subscribe(&input, |search, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                search.later(cx);
            }
        });
        SearchBox {
            input,
            name,
            text: String::new(),
            sort: Sort::Relevance,
            typing: None,
            _typed: typed,
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn sort(&self) -> Sort {
        self.sort
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Takes what is typed once no more letters come for a moment.
    fn later(&mut self, cx: &mut Context<Self>) {
        self.typing = Some(cx.spawn(async move |search, cx| {
            cx.background_executor().timer(AFTER_TYPING).await;
            let _ = search.update(cx, |search, cx| {
                let text = search.input.read(cx).value().trim().to_string();
                if text != search.text {
                    search.text = text;
                    cx.emit(Searched);
                }
            });
        }));
    }
}

impl Render for SearchBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let orders: Vec<&str> = SORTS.iter().map(|(_, name)| *name).collect();
        let chosen = SORTS.iter().position(|(sort, _)| *sort == self.sort);
        let search = cx.entity().downgrade();
        div()
            .flex()
            .items_center()
            .gap(size::CONTROL_GAP)
            .child(div().flex_1().min_w_0().child(
                text_input(&self.input, self.name.clone(), Surface::Main).icon(IconName::Search),
            ))
            .child(div().flex_none().w(size::FOUND_SORT).child(
                select("found-sort", "정렬", &orders, chosen, Surface::Main).on_select(
                    move |ix, _, cx| {
                        let _ = search.update(cx, |search, cx| {
                            if let Some((sort, _)) = SORTS.get(ix)
                                && *sort != search.sort
                            {
                                search.sort = *sort;
                                cx.emit(Searched);
                            }
                        });
                    },
                ),
            ))
    }
}

/// The categories of a search, each taken in or left out. It tells [`Narrowed`].
pub(crate) struct Filters {
    /// Each by Modrinth's name and as it is called.
    tags: &'static [(&'static str, &'static str)],
    /// `true` for one that a result has to have, `false` for one it must not.
    marks: HashMap<&'static str, bool>,
}

pub(crate) struct Narrowed;

impl EventEmitter<Narrowed> for Filters {}

impl Filters {
    pub(crate) fn new(tags: &'static [(&'static str, &'static str)]) -> Self {
        Filters {
            tags,
            marks: HashMap::new(),
        }
    }

    /// The categories a result has all of.
    pub(crate) fn with(&self) -> Vec<String> {
        self.marked(true)
    }

    /// The categories a result has none of.
    pub(crate) fn without(&self) -> Vec<String> {
        self.marked(false)
    }

    fn marked(&self, taken: bool) -> Vec<String> {
        let tags = self.tags.iter();
        tags.filter(|(tag, _)| self.marks.get(tag) == Some(&taken))
            .map(|(tag, _)| tag.to_string())
            .collect()
    }

    /// Takes a category in, or leaves it out; once more takes that back.
    fn mark(&mut self, tag: &'static str, taken: bool, cx: &mut Context<Self>) {
        match self.marks.get(tag) {
            Some(has) if *has == taken => self.marks.remove(tag),
            _ => self.marks.insert(tag, taken),
        };
        cx.emit(Narrowed);
        cx.notify();
    }

    /// One of the two buttons of a category.
    fn half(
        &self,
        tag: &'static str,
        taken: bool,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = SharedString::from(format!("tag-{tag}-{taken}"));
        let on = self.marks.get(tag) == Some(&taken);
        let focus = keyed_focus(&id.clone().into(), window, cx);
        let filters = cx.entity().downgrade();
        Button::new(id)
            .track_focus(&focus)
            .accessibility_label(name)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .relative()
            .flex()
            .items_center()
            .h(size::CONTROL_SMALL)
            .cursor_pointer()
            .when(on, |this| this.bg(color::RAISED).text_color(color::TEXT))
            .hover(|style| style.text_color(color::TEXT))
            .children(focus_mark(&focus, radius::BADGE, window))
            .on_click(move |_, _, cx| {
                let _ = filters.update(cx, |filters, cx| filters.mark(tag, taken, cx));
            })
    }
}

impl Render for Filters {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pairs: Vec<_> = self
            .tags
            .iter()
            .map(|&(tag, label)| {
                let left_out = self.marks.get(tag) == Some(&false);
                let take = self
                    .half(tag, true, label.to_string(), window, cx)
                    .px(size::FOUND_TAG_PAD)
                    .when(left_out, |this| this.line_through())
                    .child(label);
                let leave = self
                    .half(tag, false, format!("{label} 빼고 보기"), window, cx)
                    .px(size::FOUND_TAG_PAD_NO)
                    .child(icon(IconName::Ban, size::FOUND_TAG_ICON, color::DIM));
                div()
                    .flex()
                    .flex_none()
                    .overflow_hidden()
                    .rounded(radius::CHIP)
                    .bg(color::MAIN)
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(take)
                    .child(leave)
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .child(heading("found-categories", "분류"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(size::FOUND_TAG_GAP)
                    .children(pairs),
            )
    }
}

/// The name of a part of what narrows a search.
fn heading(id: &'static str, name: &'static str) -> impl IntoElement {
    div()
        .mt(size::FOUND_HEADING_ABOVE)
        .mb(size::CONTROL_GAP)
        .text(style::HEADING)
        .child(line(id, name))
}

/// What a result is pressed for, and what it says while and after.
pub(crate) struct Words {
    pub add: &'static str,
    pub adding: &'static str,
    pub added: &'static str,
}

/// What the owner of the results knows of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    /// The projects that are there already, and are not offered.
    pub held: HashSet<String>,
    /// The project that is being worked on.
    pub adding: Option<String>,
    /// Something is under way, and no other can be asked for.
    pub busy: bool,
}

/// What a search found, a page at a time. It tells [`Pressed`] of the one that
/// is asked for.
pub(crate) struct Results {
    backend: Rc<dyn Backend>,
    words: Words,
    query: Option<Query>,
    hits: Vec<Found>,
    /// How many there are on all pages, as far as the first one told.
    total: Option<u32>,
    /// How many results the pages that were taken pass over.
    passed: u32,
    /// The number of the latest question: an answer to an earlier one is
    /// dropped.
    asked: u64,
    asking: bool,
    failed: bool,
    marks: Marks,
    /// The result the keyboard stands at.
    cursor: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    pictures: Pictures,
}

pub(crate) struct Pressed(pub Found);

impl EventEmitter<Pressed> for Results {}

/// The pictures of the results. `None` is one that could not be had.
#[derive(Default)]
struct Pictures {
    had: HashMap<String, Option<Arc<Image>>>,
    wanted: VecDeque<String>,
    /// Dropping one gives it up.
    fetching: HashMap<String, Task<()>>,
}

impl Results {
    pub(crate) fn new(backend: Rc<dyn Backend>, words: Words, cx: &mut Context<Self>) -> Self {
        // What was made of the pictures for drawing them goes with them.
        cx.on_release(|results, cx| {
            for image in results.pictures.had.drain().filter_map(|(_, image)| image) {
                image.remove_asset(cx);
            }
        })
        .detach();
        Results {
            backend,
            words,
            query: None,
            hits: Vec::new(),
            total: None,
            passed: 0,
            asked: 0,
            asking: false,
            failed: false,
            marks: Marks::default(),
            cursor: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            pictures: Pictures::default(),
        }
    }

    pub(crate) fn query(&self) -> Option<&Query> {
        self.query.as_ref()
    }

    pub(crate) fn total(&self) -> Option<u32> {
        self.total
    }

    pub(crate) fn mark(&mut self, marks: Marks, cx: &mut Context<Self>) {
        if self.marks != marks {
            self.marks = marks;
            cx.notify();
        }
    }

    /// The handle of what was found, if anything was: to give it the focus.
    pub(crate) fn listed(&self) -> Option<FocusHandle> {
        (!self.hits.is_empty()).then(|| self.focus.clone())
    }

    /// Another search. What the last one found stays until this is answered.
    pub(crate) fn search(&mut self, query: Query, cx: &mut Context<Self>) {
        self.query = Some(query);
        // Nothing more is fetched of what is passed by.
        self.pictures.wanted.clear();
        self.pictures.fetching.clear();
        self.ask(0, cx);
    }

    /// Asks for the page that begins `offset` results in.
    fn ask(&mut self, offset: u32, cx: &mut Context<Self>) {
        let Some(mut query) = self.query.clone() else {
            return;
        };
        query.offset = offset;
        self.asked += 1;
        let asked = self.asked;
        self.asking = true;
        self.failed = false;
        let backend = self.backend.clone();
        cx.spawn(async move |results, cx| {
            let mut answer = backend.search_content(query.clone()).await;
            if matches!(answer, Err(Error::TooManyRequests)) {
                cx.background_executor().timer(AGAIN_AFTER).await;
                // Not for a search that was given up meanwhile.
                let wanted = results.update(cx, |results, _| results.asked == asked);
                if !matches!(wanted, Ok(true)) {
                    return;
                }
                answer = backend.search_content(query).await;
            }
            let _ = results.update(cx, |results, cx| {
                if results.asked != asked {
                    return;
                }
                results.asking = false;
                match answer {
                    Ok(page) => results.take(offset, page.hits, page.total, cx),
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot search for contents");
                        results.failed = true;
                        if offset == 0 {
                            results.hits.clear();
                            results.total = None;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn take(&mut self, offset: u32, found: Vec<Found>, total: u32, cx: &mut Context<Self>) {
        if offset == 0 {
            self.hits.clear();
            self.cursor = 0;
            self.scroll = UniformListScrollHandle::new();
        }
        let had = self.hits.len();
        for hit in found {
            // What moved on to the next page meanwhile is not listed twice.
            if !self.hits.iter().any(|there| there.project == hit.project) {
                self.hits.push(hit);
            }
        }
        self.total = Some(total);
        self.passed = offset + PAGE;
        self.want_pictures(had, cx);
    }

    /// Fetches the next page once the end of the list is near.
    fn near(&mut self, seen_to: usize, cx: &mut Context<Self>) {
        let more = self.total.is_some_and(|total| self.passed < total);
        if seen_to + 2 >= self.hits.len() && more && !self.asking && !self.failed {
            self.ask(self.passed, cx);
        }
    }

    fn again(&mut self, cx: &mut Context<Self>) {
        match self.hits.is_empty() {
            true => self.ask(0, cx),
            false => self.ask(self.passed, cx),
        }
    }

    /// Fetches the pictures of the results from `from` on, and lets those go
    /// that are not listed any more.
    fn want_pictures(&mut self, from: usize, cx: &mut Context<Self>) {
        if from == 0 {
            let listed: HashSet<&String> = self
                .hits
                .iter()
                .filter_map(|hit| hit.icon.as_ref())
                .collect();
            self.pictures.had.retain(|url, image| {
                let stays = listed.contains(url);
                if let Some(image) = image.take_if(|_| !stays) {
                    image.remove_asset(cx);
                }
                stays
            });
        }
        let urls = self.hits.iter().skip(from);
        let urls = urls.filter_map(|hit| hit.icon.clone());
        self.pictures.wanted.extend(urls);
        self.fetch_pictures(cx);
    }

    fn fetch_pictures(&mut self, cx: &mut Context<Self>) {
        while self.pictures.fetching.len() < PICTURES {
            let Some(url) = self.pictures.wanted.pop_front() else {
                return;
            };
            if self.pictures.had.contains_key(&url) || self.pictures.fetching.contains_key(&url) {
                continue;
            }
            let fetched = self.backend.content_icon(url.clone());
            let of = url.clone();
            let task = cx.spawn(async move |results, cx| {
                let bytes = fetched.await;
                let _ = results.update(cx, |results, cx| {
                    results.pictures.fetching.remove(&of);
                    let image = bytes.ok().and_then(picture);
                    results.pictures.had.insert(of, image);
                    results.fetch_pictures(cx);
                    cx.notify();
                });
            });
            self.pictures.fetching.insert(url, task);
        }
    }

    fn press(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(ix) else {
            return;
        };
        if !self.marks.busy && !self.marks.held.contains(&hit.project) {
            cx.emit(Pressed(hit.clone()));
        }
    }

    fn move_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.cursor = ix;
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.near(ix + 1, cx);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A button of a result takes its own keys.
        if !self.focus.is_focused(window) || event.keystroke.modifiers.modified() {
            return;
        }
        let Some(last) = self.hits.len().checked_sub(1) else {
            return;
        };
        let at = self.cursor.min(last);
        match event.keystroke.key.as_str() {
            "up" => self.move_to(at.saturating_sub(1), cx),
            "down" => self.move_to((at + 1).min(last), cx),
            "home" => self.move_to(0, cx),
            "end" => self.move_to(last, cx),
            "enter" | "space" => self.press(at, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The button of the result at `ix`, or what stands in its place.
    fn act(&self, ix: usize, hit: &Found, cx: &mut Context<Self>) -> AnyElement {
        let title = &hit.title;
        let id = SharedString::from(format!("found-act-{}", hit.project));
        let words = &self.words;
        let still = |name: String, said: &'static str, front: AnyElement| {
            Button::new(id.clone())
                .accessibility_label(name)
                .disabled(true)
                .tab_stop(false)
                .flex()
                .flex_none()
                .items_center()
                .h(size::CONTROL_COMPACT)
                .px(size::CONTROL_SMALL_PAD)
                .gap(size::CONTROL_GAP)
                .rounded(radius::CONTROL)
                .text(style::LABEL)
                .child(front)
                .child(said)
        };
        if self.marks.adding.as_ref() == Some(&hit.project) {
            let name = format!("{title} {}", words.adding);
            return still(name, words.adding, spinner().into_any_element())
                .bg(color::RAISED)
                .into_any_element();
        }
        if self.marks.held.contains(&hit.project) {
            let name = format!("{title} {}", words.added);
            let check = icon(IconName::Check, size::ICON, color::DIM).into_any_element();
            return still(name, words.added, check)
                .text_color(color::DIM)
                .into_any_element();
        }
        let results = cx.entity().downgrade();
        button(id.clone(), words.add, BtnStyle::Secondary)
            .name(format!("{title} {}", words.add))
            .icon(IconName::Plus)
            .compact()
            .disabled(self.marks.busy)
            .tab_stop(ix == self.cursor)
            .on_click(move |_, _, cx| {
                let _ = results.update(cx, |results, cx| results.press(ix, cx));
            })
            .into_any_element()
    }

    /// The card of the result at `ix`. All are of one height, which is what
    /// lets only those be drawn that are seen.
    fn found(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let hit = self.hits.get(ix).cloned()?;
        let cursor = ix == self.cursor;
        let tags: Vec<&str> = hit
            .categories
            .iter()
            .filter_map(|category| {
                let found = CONTENT_CATEGORIES.iter().find(|(tag, _)| tag == category);
                found.map(|(_, label)| *label)
            })
            .collect();
        let count = text::amount(hit.downloads);
        let downloads = format!("받은 횟수 {count}");
        let changed = format!("{} 수정", text::since(hit.modified, SystemTime::now()));
        let said = [
            hit.author.as_str(),
            hit.description.as_str(),
            &tags.join(", "),
            &downloads,
            &changed,
        ]
        .join(", ");

        let color = color::SERVER_TILES[ix % color::SERVER_TILES.len()];
        let letter: SharedString = hit
            .title
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();
        let tile = move || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(size::FOUND_PICTURE)
                .rounded(radius::SERVER)
                .bg(color)
                .text(style::NUMBER)
                .text_color(color::NAV)
                .child(letter.clone())
                .into_any_element()
        };
        let image = hit
            .icon
            .as_ref()
            .and_then(|url| self.pictures.had.get(url))
            .and_then(Clone::clone);
        let picture = match image {
            Some(image) => img(image)
                .flex_none()
                .size(size::FOUND_PICTURE)
                .rounded(radius::SERVER)
                .with_fallback(tile)
                .into_any_element(),
            None => tile(),
        };

        let words = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(size::FOUND_TAG_GAP)
                    .min_w_0()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text(style::HEADING)
                            .child(hit.title.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .child(hit.author.clone()),
                    ),
            )
            .child(
                div()
                    .mb(size::FOUND_DESCRIPTION_BELOW)
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .line_clamp(2)
                    .child(hit.description.clone()),
            )
            .child(
                div()
                    .flex()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .gap(size::FOUND_TAG_GAP)
                    .children(tags.into_iter().map(|label| {
                        div()
                            .flex_none()
                            .px(size::CONTROL_GAP)
                            .rounded(radius::BADGE)
                            .bg(color::RAISED)
                            .text(style::CAPTION)
                            .child(label)
                    })),
            );
        let side = div()
            .flex()
            .flex_none()
            .flex_col()
            .items_end()
            .justify_between()
            .gap(size::CONTROL_GAP)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(downloads)
                    .child(changed),
            )
            .child(self.act(ix, &hit, cx));

        let out = size::FOCUS_LINE + size::FOCUS_GAP;
        let mark = (cursor && self.focus.is_focused(window)).then(|| {
            div()
                .absolute()
                .top(out)
                .bottom(out)
                .left(out)
                .right(out)
                .children(focus_mark(&self.focus, radius::CARD, window))
        });
        let results = cx.entity().downgrade();
        let row = div()
            .id(("found", ix))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(hit.title.clone()))
            .aria_description(SharedString::from(said))
            .aria_selected(cursor)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(self.total.unwrap_or_default() as usize)
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .flex()
            .w_full()
            .h(size::FOUND_CARD)
            .overflow_hidden()
            .gap(size::FOUND_GAP)
            .p(size::FOUND_PAD)
            .rounded(radius::CARD)
            .bg(color::CARD)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = results.update(cx, |results, cx| {
                    results.cursor = ix;
                    cx.notify();
                });
            })
            .child(picture)
            .child(words)
            .child(side)
            .children(mark);
        // The room between two cards is part of the line, and so is the room
        // beside them where the scroll bar lies.
        Some(
            div()
                .w_full()
                .h(size::FOUND_CARD + size::FOUND_BETWEEN)
                .pr(size::FOUND_BAR_ROOM)
                .child(row)
                .into_any_element(),
        )
    }

    /// The line that the search did not work, with the way to try again.
    fn unreached(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let results = cx.entity().downgrade();
        card()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(size::CONTENT_GAP)
            .py(size::CONTENT_CARD_PAD)
            .pr(size::CONTENT_CARD_PAD)
            .pl(size::CONTENT_CARD_PAD_LEFT)
            .child(line("found-unreached", "Modrinth에 연결할 수 없습니다"))
            .child(
                button("found-again", "다시 시도", BtnStyle::Secondary)
                    .compact()
                    .on_click(move |_, _, cx| {
                        let _ = results.update(cx, |results, cx| results.again(cx));
                    }),
            )
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unreached = self.failed.then(|| self.unreached(cx));
        if self.hits.is_empty() {
            let nothing = (self.total.is_some() && !self.asking).then(|| {
                card().p(size::CONTENT_CARD_PAD_LEFT).child(line(
                    "found-none",
                    "맞는 것이 없습니다. 필터를 줄이거나 다른 이름으로 찾아보세요.",
                ))
            });
            return div()
                .size_full()
                .flex()
                .flex_col()
                .children(unreached)
                .children(nothing);
        }
        let lines = uniform_list(
            "found-rows",
            self.hits.len(),
            cx.processor(|results, range: std::ops::Range<usize>, window, cx| {
                results.near(range.end, cx);
                range
                    .filter_map(|ix| results.found(ix, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll);
        let area = div()
            .id("found-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label("찾은 것")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .on_key_down(cx.listener(Self::on_key))
            .child(lines);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(size::FOUND_BETWEEN)
            .child(
                with_scrollbar(
                    div().size_full().child(area),
                    "found-bar",
                    &self.scroll,
                    Pixels::ZERO,
                )
                .flex_1()
                .min_h_0()
                // The bar stands in the margin of the page: the cards end
                // where the box above them does.
                .mr(-size::FOUND_BAR_ROOM),
            )
            .children(unreached)
    }
}

/// The picture to draw from what was fetched. Decoding it is left to whoever
/// draws it, which does so beside the drawing.
fn picture(bytes: Vec<u8>) -> Option<Arc<Image>> {
    let format = match bytes.get(..4)? {
        [0x89, b'P', b'N', b'G'] => ImageFormat::Png,
        [0xff, 0xd8, ..] => ImageFormat::Jpeg,
        [b'G', b'I', b'F', _] => ImageFormat::Gif,
        [b'R', b'I', b'F', b'F'] => ImageFormat::Webp,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

/// Finding as the page of contents does it: for its server and its tab.
pub(super) struct Finding {
    pub(super) kind: Kind,
    search: Entity<SearchBox>,
    filters: Entity<Filters>,
    pub(super) results: Entity<Results>,
    only_fit: bool,
    /// The projects that are there or wait to be, as far as was told.
    pub(super) held: HashSet<String>,
    /// The one that was asked for last.
    adding: Option<String>,
    /// The number of the latest question about `held`.
    asked: u64,
    _told: [Subscription; 4],
}

impl ContentPage {
    pub(super) fn open_finding(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let name = text::kind_name(kind);
        let backend = self.model.read(cx).backend().clone();
        let search = cx.new(|cx| SearchBox::new(format!("{name} 이름으로 찾기"), window, cx));
        let filters = cx.new(|_| Filters::new(&CONTENT_CATEGORIES));
        let words = Words {
            add: "넣기",
            adding: "넣는 중",
            added: "넣음",
        };
        let results = cx.new(|cx| Results::new(backend, words, cx));
        let told = [
            cx.subscribe(&search, |page, _, _: &Searched, cx| page.search_anew(cx)),
            cx.subscribe(&filters, |page, _, _: &Narrowed, cx| page.search_anew(cx)),
            cx.subscribe_in(
                &results,
                window,
                |page, _, pressed: &Pressed, window, cx| {
                    page.add(&pressed.0, window, cx);
                },
            ),
            // For the count in the header.
            cx.observe(&results, |_, _, cx| cx.notify()),
        ];
        search.update(cx, |search, cx| search.focus(window, cx));
        self.finding = Some(Finding {
            kind,
            search,
            filters,
            results,
            only_fit: true,
            held: HashSet::new(),
            adding: None,
            asked: 0,
            _told: told,
        });
        self.search_anew(cx);
        self.refresh_finding(window, cx);
        cx.notify();
    }

    fn close_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finding = None;
        self.tab_focus.focus(window, cx);
        cx.notify();
    }

    /// What is searched for now, as the server is.
    fn finding_query(&self, cx: &App) -> Option<Query> {
        let finding = self.finding.as_ref()?;
        let config = &self.model.read(cx).current()?.config;
        let search = finding.search.read(cx);
        let filters = finding.filters.read(cx);
        let fits = fit(config.kind, config.loader, &config.game, finding.kind);
        Some(Query {
            text: search.text().to_string(),
            fit: fits.filter(|_| finding.only_fit),
            what: What::Content(finding.kind),
            with: filters.with(),
            without: filters.without(),
            sort: search.sort(),
            offset: 0,
        })
    }

    /// Searches, unless that is what was searched for last.
    pub(super) fn search_anew(&mut self, cx: &mut Context<Self>) {
        let (Some(query), Some(finding)) = (self.finding_query(cx), &self.finding) else {
            return;
        };
        finding.results.update(cx, |results, cx| {
            if results.query() != Some(&query) {
                results.search(query, cx);
            }
        });
    }

    /// Asks what the server has by now, so that it is not offered.
    pub(super) fn refresh_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(server), Some(finding)) = (self.server.clone(), &mut self.finding) else {
            return;
        };
        finding.asked += 1;
        let (asked, kind) = (finding.asked, finding.kind);
        let held = self
            .model
            .read(cx)
            .backend()
            .content_projects(&server, kind);
        cx.spawn_in(window, async move |page, cx| {
            let held = held.await;
            let _ = page.update_in(cx, |page, _, cx| {
                if page.server.as_ref() != Some(&server) {
                    return;
                }
                let Some(finding) = &mut page.finding else {
                    return;
                };
                if finding.asked != asked || finding.kind != kind {
                    return;
                }
                match held {
                    Ok(held) => finding.held = held,
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot tell what is there");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The result that shows that it is being put in, if one is: none while
    /// anything else is done.
    pub(super) fn working_on(&mut self, project: Option<String>) {
        if let Some(finding) = &mut self.finding {
            finding.adding = project;
        }
    }

    /// Tells the results what there is and what is under way.
    pub(super) fn mark_finding(&mut self, cx: &mut Context<Self>) {
        let busy = self.busy().is_some();
        let Some(finding) = &self.finding else {
            return;
        };
        let marks = Marks {
            held: finding.held.clone(),
            adding: finding.adding.clone().filter(|_| busy),
            busy,
        };
        finding
            .results
            .update(cx, |results, cx| results.mark(marks, cx));
    }

    fn add(&mut self, hit: &Found, window: &mut Window, cx: &mut Context<Self>) {
        let Some(finding) = &self.finding else {
            return;
        };
        let kind = finding.kind;
        self.put_in(
            kind,
            hit.project.clone(),
            None,
            hit.title.clone(),
            window,
            cx,
        );
    }

    /// Asks what putting in the best version of a project, or the one named,
    /// takes, asks about what speaks against it, and puts it in.
    pub(super) fn put_in(
        &mut self,
        kind: Kind,
        project: String,
        version: Option<String>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if self.busy.contains_key(&server) {
            return;
        }
        self.busy.insert(server.clone(), Vec::new());
        self.working_on(version.is_none().then(|| project.clone()));
        let backend = self.model.read(cx).backend().clone();
        let chosen = backend.choose_content(&server, kind, project.clone(), version.clone());
        cx.spawn_in(window, async move |page, cx| {
            let chosen = chosen.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.busy.remove(&server);
                cx.notify();
                // Nothing is put in unseen, and nothing is said of it.
                if page.server.as_ref() != Some(&server)
                    || !page.shown
                    || page.kind(cx) != Some(kind)
                {
                    return;
                }
                let failed = match version {
                    None => "넣지 못했습니다",
                    Some(_) => "바꾸지 못했습니다",
                };
                let choice = match chosen {
                    Ok(choice) => choice,
                    Err(error) => {
                        page.fail(&server, failed, &error, cx);
                        return;
                    }
                };
                if choice.puts.is_empty() && choice.on.is_empty() {
                    // Nothing to do, unless nothing of it fits.
                    if choice.missing.is_empty() {
                        page.load(window, cx);
                    } else {
                        let why = Notice::new(name, "이 서버에 맞는 것이 없습니다");
                        page.model.update(cx, |model, cx| {
                            model.fail(failed, vec![why], cx);
                        });
                    }
                    return;
                }
                let number = choice
                    .puts
                    .iter()
                    .find(|put| put.version.project == project)
                    .map_or_else(String::new, |put| put.version.number.clone());
                let (title, yes) = match version {
                    None => (format!("{name}{} 넣을까요?", object(&name)), "넣기"),
                    Some(_) => (
                        format!("{name} {number}{} 바꿀까요?", toward(&number)),
                        "바꾸기",
                    ),
                };
                let changes = version.is_some();
                let reasons = text::before_putting(&choice);
                page.ask(title, reasons, yes, window, cx, move |page, window, cx| {
                    let said = match changes {
                        true => Said::Changed(name.clone(), number.clone()),
                        false => Said::Added {
                            project: project.clone(),
                            name: name.clone(),
                            along: choice.along.clone(),
                        },
                    };
                    let puts = choice.puts.iter().cloned().map(Edit::Put);
                    let on = choice.on.iter().cloned().map(Edit::On);
                    page.change(puts.chain(on).collect(), said, window, cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    /// Where the focus goes that nothing has while something is being found.
    pub(super) fn focus_finding(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(finding) = &self.finding else {
            return false;
        };
        match finding.results.read(cx).listed() {
            Some(results) => results.focus(window, cx),
            None => finding
                .search
                .update(cx, |search, cx| search.focus(window, cx)),
        }
        cx.notify();
        true
    }

    /// The page while something is being found.
    pub(super) fn finding_view(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let finding = self.finding.as_ref()?;
        let config = &self.model.read(cx).current()?.config;
        let name = text::kind_name(finding.kind);
        let title = format!("{name} 찾기");
        let fits = format!("{}, {}", config.game, kind_name(config.kind));
        let has_fit = fit(config.kind, config.loader, &config.game, finding.kind).is_some();
        let count = finding.results.read(cx).total();

        let page = cx.entity().downgrade();
        let back_id = SharedString::from("found-back");
        let back_focus = keyed_focus(&back_id.clone().into(), window, cx);
        let back = Button::new(back_id)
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
            .text(style::HEADING)
            .cursor_pointer()
            .hover(|style| style.bg(color::CARD))
            .child(icon(IconName::ArrowLeft, size::NAV_ICON, color::TEXT))
            .child(title)
            .children(focus_mark(&back_focus, radius::CONTROL, window))
            .on_click(move |_, window, cx| {
                let _ = page.update(cx, |page, cx| page.close_finding(window, cx));
            });
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .mb(size::CONTENT_GAP)
            .child(back)
            .children(count.map(|count| {
                div()
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(line("found-count", format!("{count}개")))
            }));

        let page = cx.entity().downgrade();
        let only = checkbox("found-fit", "맞는 것만 보기", finding.only_fit && has_fit)
            .note(fits)
            .on_change(move |on, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    if let Some(finding) = &mut page.finding {
                        finding.only_fit = on;
                        page.search_anew(cx);
                        cx.notify();
                    }
                });
            });
        let narrowing = card()
            .id("found-filters")
            .flex_none()
            .w(size::FOUND_FILTERS)
            .h_full()
            .p(size::FOUND_PAD)
            .overflow_y_scroll()
            .child(
                div()
                    .mb(size::CONTROL_GAP)
                    .text(style::HEADING)
                    .child(line("found-fitting", "서버와 맞추기")),
            )
            .child(only)
            .child(finding.filters.clone());

        let body = div()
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
                    .child(finding.search.clone())
                    .child(div().flex_1().min_h_0().child(finding.results.clone())),
            );
        Some(
            div()
                .size_full()
                .min_h_0()
                .flex()
                .flex_col()
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }
}
