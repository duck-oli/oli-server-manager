//! What a search found: the cards, their pictures, and the next page.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Image, ImageFormat,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    Render, Role, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Task, TestSupportExt as _, UniformListScrollHandle, Window, base::Button,
    div, img, prelude::FluentBuilder as _, uniform_list,
};
use mcsm_core::{
    Error,
    content::modrinth::{Found, Query},
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, button, card, focus_mark, focus_mark_within, icon, keyed_focus,
    reveal, spinner,
    tokens::{StyledText as _, color, radius, size, text as style},
    with_scrollbar,
};

use super::super::text;
use crate::{
    backend::Backend,
    messages::kind_of,
    pages::{clearing, nothing_found},
    shell::line,
};

/// After how long a question that was one too many is asked once more.
const AGAIN_AFTER: Duration = Duration::from_secs(3);
/// How many results one page of a search passes over.
const PAGE: u32 = 20;
/// How many pictures are fetched at once.
const PICTURES: usize = 4;

/// Where Modrinth shows the project of this slug, of which `section` is the
/// sort, as "plugin". A slug is told by a server on the internet: only one that
/// is nothing but a name becomes an address.
pub(crate) fn modrinth_page(section: &str, slug: &str) -> Option<String> {
    let plain = |letter: char| letter.is_ascii_alphanumeric() || "-_".contains(letter);
    (!slug.is_empty() && slug.chars().all(plain))
        .then(|| format!("https://modrinth.com/{section}/{slug}"))
}

/// What a result is pressed for, and what it says while and after.
pub(crate) struct Words {
    pub add: &'static str,
    pub adding: &'static str,
    pub added: &'static str,
    /// Before the word of the button, if the owner has one.
    pub icon: Option<IconName>,
}

/// What a card says of a result before its categories.
pub(crate) type Lead = Rc<dyn Fn(&Found) -> Option<String>>;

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
    /// Of Modrinth's pages: what sort of thing is found.
    section: &'static str,
    /// The categories that are shown, by Modrinth's name and as each is called.
    tags: &'static [(&'static str, &'static str)],
    lead: Option<Lead>,
    search_box: Option<Entity<InputState>>,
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
    /// Another search is under way: what is listed is of the one before, and
    /// cannot be chosen.
    renewing: bool,
    /// Other words stand in the box than those the list is of.
    outdated: bool,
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
    pub(crate) fn new(
        backend: Rc<dyn Backend>,
        words: Words,
        tags: &'static [(&'static str, &'static str)],
        section: &'static str,
        cx: &mut Context<Self>,
    ) -> Self {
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
            section,
            tags,
            lead: None,
            search_box: None,
            query: None,
            hits: Vec::new(),
            total: None,
            passed: 0,
            asked: 0,
            asking: false,
            renewing: false,
            outdated: false,
            failed: false,
            marks: Marks::default(),
            cursor: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            pictures: Pictures::default(),
        }
    }

    /// The box whose words these are the results of: what finds nothing offers
    /// to empty it.
    pub(crate) fn set_search_box(&mut self, input: Entity<InputState>) {
        self.search_box = Some(input);
    }

    pub(crate) fn set_lead(&mut self, lead: Lead, cx: &mut Context<Self>) {
        self.lead = Some(lead);
        cx.notify();
    }

    pub(crate) fn query(&self) -> Option<&Query> {
        self.query.as_ref()
    }

    /// Of the search that is listed: none while another is under way.
    pub(crate) fn total(&self) -> Option<u32> {
        self.total.filter(|_| !self.renewing)
    }

    /// Nothing found can be chosen: something is under way, or the list is not
    /// of the words that stand in the box.
    fn locked(&self) -> bool {
        self.marks.busy || self.renewing || self.outdated
    }

    /// Whether the box has other words than those that were searched.
    pub(crate) fn set_outdated(&mut self, outdated: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.outdated, outdated) != outdated {
            cx.notify();
        }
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
        self.renewing = true;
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
                results.renewing = false;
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
        // Modrinth can count more than it gives: an empty page is the end.
        self.passed = match found.is_empty() {
            true => total,
            false => offset + PAGE,
        };
        let had = self.hits.len();
        for hit in found {
            // What moved on to the next page meanwhile is not listed twice.
            if !self.hits.iter().any(|there| there.project == hit.project) {
                self.hits.push(hit);
            }
        }
        self.total = Some(total);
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
        if !self.locked() && !self.marks.held.contains(&hit.project) {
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
            .when_some(words.icon, |button, icon| button.icon(icon))
            .compact()
            .disabled(self.locked())
            .tab_stop(ix == self.cursor)
            .on_click(move |_, _, cx| {
                let _ = results.update(cx, |results, cx| results.press(ix, cx));
            })
            .into_any_element()
    }

    /// The name of a result, which opens its page where it has one.
    fn name(&self, hit: &Found, cursor: bool, window: &mut Window, cx: &mut App) -> AnyElement {
        let words = div().min_w_0().truncate().child(hit.title.clone());
        let Some(page) = modrinth_page(self.section, &hit.slug) else {
            return div()
                .min_w_0()
                .text(style::HEADING)
                .child(words)
                .into_any_element();
        };
        let id = SharedString::from(format!("found-page-{}", hit.project));
        let focus = keyed_focus(&id.clone().into(), window, cx);
        Button::new(id)
            .track_focus(&focus)
            .role(Role::Link)
            .accessibility_label(format!("{} Modrinth에서 보기", hit.title))
            .tab_stop(cursor)
            .relative()
            .flex()
            .min_w_0()
            .rounded(radius::BADGE)
            .cursor_pointer()
            .text(style::HEADING)
            .text_color(color::BAR_2)
            .hover(|name| name.underline())
            .child(words)
            .children(focus_mark(&focus, radius::BADGE, window))
            .on_click(move |_, _, cx| cx.open_url(&page))
            .into_any_element()
    }

    /// The card of the result at `ix`. All are of one height, which is what
    /// lets only those be drawn that are seen.
    fn found(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let hit = self.hits.get(ix).cloned()?;
        let cursor = ix == self.cursor;
        let categories = hit.categories.iter().filter_map(|category| {
            let found = self.tags.iter().find(|(tag, _)| tag == category);
            found.map(|(_, label)| label.to_string())
        });
        let lead = self.lead.as_ref().and_then(|lead| lead(&hit));
        let tags: Vec<String> = lead.into_iter().chain(categories).collect();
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
                    .child(self.name(&hit, cursor, window, cx))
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

        let mark = cursor.then(|| focus_mark_within(&self.focus, radius::CARD, window));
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
            .children(mark.flatten());
        // The room between two cards is part of the line, and so is the room
        // beside them where the scroll bar lies.
        Some(
            div()
                .w_full()
                .h(size::FOUND_CARD + size::FOUND_BETWEEN)
                .pr(size::BAR_ROOM)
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

impl Results {
    /// Says that more is being fetched, or that another search is under way.
    fn asked_line(&self) -> impl IntoElement + use<> {
        let words = self
            .asking
            .then_some(match self.renewing || self.hits.is_empty() {
                true => "찾는 중",
                false => "더 가져오는 중",
            });
        reveal("found-asking", words, |words, _, _| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap(size::CHIP_GAP)
                .pt(size::FOUND_BETWEEN)
                .text_color(color::DIM)
                .child(spinner())
                .child(
                    div()
                        .id("found-asking")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(words)
                        .child(words),
                )
        })
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unreached = self.failed.then(|| self.unreached(cx));
        if self.hits.is_empty() {
            let nothing = (self.total.is_some() && !self.asking).then(|| {
                let words = "맞는 것이 없습니다. 필터를 줄이거나 다른 이름으로 찾아보세요.";
                let clear = self
                    .search_box
                    .as_ref()
                    .and_then(|input| clearing(input, cx));
                nothing_found("found-none", words, clear)
            });
            return div()
                .size_full()
                .flex()
                .flex_col()
                .children(unreached)
                .children(nothing)
                .child(self.asked_line());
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
                .mr(-size::BAR_ROOM),
            )
            // Each brings its own room above, so that nothing is left of it.
            .children(unreached.map(|unreached| div().pt(size::FOUND_BETWEEN).child(unreached)))
            .child(self.asked_line())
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

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AppContext as _, TestAppContext, VisualTestContext,
        test::{TestQueryExt as _, TestWindowExt as _},
    };
    use mcsm_core::content::{
        Kind,
        modrinth::{Sort, What},
    };

    use super::*;
    use crate::demo::DemoBackend;

    #[gpui_kit::test]
    fn the_categories_of_a_result_are_called_by_the_table_the_results_were_given(
        cx: &mut TestAppContext,
    ) {
        // One that a modpack has, and nothing else.
        const TAGS: &[(&str, &str)] = &[("kitchen-sink", "이것저것")];
        cx.update(mcsm_ui::init);
        let demo = DemoBackend::content_mockup();
        demo.set_content_results(
            Kind::Plugin,
            vec![Found {
                project: "pack".to_string(),
                slug: "pack".to_string(),
                title: "Pack".to_string(),
                author: "someone".to_string(),
                description: "하는 일".to_string(),
                categories: vec!["kitchen-sink".to_string()],
                loaders: Vec::new(),
                games: Vec::new(),
                downloads: 12,
                modified: SystemTime::now(),
                icon: None,
            }],
        );
        let backend: Rc<dyn Backend> = Rc::new(demo);
        let words = Words {
            add: "넣기",
            adding: "넣는 중",
            added: "넣음",
            icon: Some(IconName::Plus),
        };
        let results = cx.add_window(|_, cx| Results::new(backend, words, TAGS, "modpack", cx));
        results
            .update(cx, |results, _, cx| {
                let query = Query {
                    text: String::new(),
                    fit: None,
                    what: What::Content(Kind::Plugin),
                    with: Vec::new(),
                    without: Vec::new(),
                    sort: Sort::Relevance,
                    offset: 0,
                };
                results.search(query, cx);
            })
            .unwrap();
        cx.run_until_parked();
        VisualTestContext::from_window(results.into(), cx).simulate_accessibility_activation();
        cx.run_until_parked();
        let said = cx
            .update_window(results.into(), |_, window, cx| {
                window.render_frame(cx);
                let card = window.find_by_label("Pack");
                card.description().unwrap_or_default().to_string()
            })
            .unwrap();
        assert!(said.contains("이것저것"), "{said}");
    }
}
