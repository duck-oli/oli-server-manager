//! Finding at Modrinth what is for friends only: what runs in a friend's game,
//! for the server's version and the loader their game takes. CurseForge is
//! looked at on its page, and what is got there by hand goes in as a file of
//! this PC does. The parts are those of the page of contents.

use std::{collections::HashSet, path::PathBuf};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window, base::Button, div,
};
use mcsm_core::{
    content::{
        Kind,
        modrinth::{Found, Query, What},
    },
    friends::loaders_for,
};
use mcsm_link::{LoaderKind, Place};
use mcsm_ui::{
    IconName, Rise as _, Surface, arriving_in, card, focus_mark, icon, keyed_focus, segmented,
    tokens::{StyledText as _, color, radius, size, text as style},
    web::{self, Chosen, Offer, Web},
    with_scrollbar,
};

use super::{FriendsPage, text};
use crate::{
    messages::{Notice, kind_of},
    pages::content::find::{
        CONTENT_CATEGORIES, Filters, Marks, Narrowed, Pressed, Results, SearchBox, Searched, Typed,
        Words,
    },
    shell::line,
};

/// Modrinth's categories of resource packs and of shaders, as they are called.
const PACK_CATEGORIES: [(&str, &str); 10] = [
    ("vanilla-like", "바닐라풍"),
    ("realistic", "사실적"),
    ("simplistic", "단순"),
    ("themed", "테마"),
    ("utility", "편의"),
    ("decoration", "장식"),
    ("16x", "16x"),
    ("32x", "32x"),
    ("64x", "64x"),
    ("128x", "128x"),
];
const SHADER_CATEGORIES: [(&str, &str); 7] = [
    ("vanilla-like", "바닐라풍"),
    ("realistic", "사실적"),
    ("fantasy", "판타지"),
    ("cartoon", "만화풍"),
    ("low", "저사양"),
    ("medium", "중간"),
    ("high", "고사양"),
];

fn categories(place: Place) -> &'static [(&'static str, &'static str)] {
    match place {
        Place::Mod => &CONTENT_CATEGORIES,
        Place::ResourcePack => &PACK_CATEGORIES,
        Place::Shader => &SHADER_CATEGORIES,
    }
}

/// The page of CurseForge with what goes into `place`.
fn curseforge(place: Place) -> &'static str {
    match place {
        Place::Mod => web::address(Some(Kind::Mod)),
        Place::ResourcePack => "https://www.curseforge.com/minecraft/search?class=texture-packs",
        Place::Shader => "https://www.curseforge.com/minecraft/search?class=shaders",
    }
}

pub(super) struct Finding {
    pub(super) place: Place,
    search: Entity<SearchBox>,
    filters: Entity<Filters>,
    narrowing: ScrollHandle,
    results: Entity<Results>,
    /// Whether CurseForge is chosen, whose view is in place of the search.
    curseforge: bool,
    /// What CurseForge's side has going, from the first time it is chosen: it
    /// goes on while Modrinth is looked at.
    web: Option<(Entity<Web>, Subscription)>,
    /// A file that was got by hand is going in.
    pub(super) putting: bool,
    /// The projects that are there, as far as was told.
    held: HashSet<String>,
    /// The one that is being put in.
    adding: Option<String>,
    /// The number of the latest question about `held`.
    asked: u64,
    _told: [Subscription; 5],
}

impl FriendsPage {
    pub(super) fn open_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.tab().place() else {
            return;
        };
        let name = text::name(place);
        let backend = self.model.read(cx).backend().clone();
        let categories = categories(place);
        let search = cx.new(|cx| SearchBox::new(format!("{name} 이름으로 찾기"), window, cx));
        let filters = cx.new(|_| Filters::new(categories).first());
        let words = Words {
            add: "넣기",
            adding: "넣는 중",
            added: "넣음",
            icon: Some(IconName::Plus),
        };
        let section = text::section(place);
        let results = cx.new(|cx| Results::new(backend, words, categories, section, cx));
        let input = search.read(cx).input();
        results.update(cx, |results, _| results.set_search_box(input));
        let told = [
            cx.subscribe(&search, |page, _, _: &Searched, cx| {
                page.search_anew(cx);
                page.mark_outdated(cx);
            }),
            cx.subscribe(&search, |page, _, _: &Typed, cx| page.mark_outdated(cx)),
            cx.subscribe(&filters, |page, _, _: &Narrowed, cx| page.search_anew(cx)),
            cx.subscribe_in(
                &results,
                window,
                |page, _, pressed: &Pressed, window, cx| page.add(&pressed.0, window, cx),
            ),
            // For the count in the header.
            cx.observe(&results, |_, _, cx| cx.notify()),
        ];
        search.update(cx, |search, cx| search.focus(window, cx));
        self.finding = Some(Finding {
            place,
            search,
            filters,
            narrowing: ScrollHandle::new(),
            results,
            curseforge: false,
            web: None,
            putting: false,
            held: HashSet::new(),
            adding: None,
            asked: 0,
            _told: told,
        });
        self.search_anew(cx);
        self.refresh_finding(window, cx);
        cx.notify();
    }

    pub(super) fn close_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finding = None;
        self.tab_focus.focus(window, cx);
        cx.notify();
    }

    /// Looks for more on CurseForge, or on Modrinth again. What was watched
    /// for and has come on CurseForge's side goes on until the page is left.
    pub(super) fn choose_source(
        &mut self,
        curseforge_chosen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.model.read(cx).backend().clone();
        let Some(finding) = &mut self.finding else {
            return;
        };
        if curseforge_chosen == finding.curseforge {
            return;
        }
        finding.curseforge = curseforge_chosen;
        if curseforge_chosen && finding.web.is_none() {
            let offer = Offer {
                take: "넣기",
                sign: Some(IconName::Plus),
                sizes: false,
                pad: (size::WEB_PAD_X, size::WEB_PAD_Y),
            };
            let address = curseforge(finding.place);
            let web = cx.new(|cx| Web::new(backend, address, offer, window, cx));
            let chosen = cx.subscribe_in(&web, window, |page, _, chosen: &Chosen, window, cx| {
                page.put_downloaded(chosen.0.path.clone(), window, cx);
            });
            finding.web = Some((web, chosen));
        } else if let (true, Some((web, _))) = (curseforge_chosen, &finding.web) {
            // What is gone meanwhile has no card.
            web.update(cx, |web, cx| web.look(cx));
        }
        cx.notify();
    }

    fn web(&self) -> Option<&Entity<Web>> {
        let web = self.finding.as_ref()?.web.as_ref()?;
        Some(&web.0)
    }

    /// Watches the downloads folder, as pressing the button of CurseForge does,
    /// without opening the page.
    pub(super) fn watch_web(&self, cx: &mut Context<Self>) {
        if let Some(web) = self.web() {
            web.update(cx, |web, cx| web.watch(cx));
        }
    }

    /// The page is left: the downloads folder is not looked at any more.
    pub(super) fn leave_web(&self, cx: &mut Context<Self>) {
        if let Some(web) = self.web() {
            web.update(cx, |web, cx| web.leave(cx));
        }
    }

    /// These files were put in, so none of them is offered again.
    pub(super) fn put_from_web(&self, files: &[PathBuf], cx: &mut Context<Self>) {
        if let Some(web) = self.web() {
            web.update(cx, |web, cx| web.put_in(files, cx));
        }
    }

    /// The card of a file that went in is gone, with the button that was
    /// pressed: the keyboard goes to the one that opens the page.
    pub(super) fn focus_web(&self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.finding.as_ref().filter(|finding| finding.curseforge);
        if let (true, Some(web)) = (self.shown, chosen.and(self.web())) {
            web.update(cx, |web, cx| web.focus(window, cx));
        }
    }

    /// The putting of these files was taken back: each is offered again.
    pub(super) fn give_back_to_web(&self, files: &[PathBuf], cx: &mut Context<Self>) {
        if let Some(web) = self.web() {
            web.update(cx, |web, cx| web.give_back(files, cx));
        }
    }

    /// What is searched for now. A server without mods takes Fabric with the
    /// first mod that is put in for friends.
    fn finding_query(&self, cx: &App) -> Option<Query> {
        let finding = self.finding.as_ref()?;
        let server = self.server.as_ref()?;
        let model = self.model.read(cx);
        let item = model.servers().iter().find(|item| &item.id == server)?;
        let game = item.view()?.config.game.clone();
        let loader = self.choices().and_then(|choices| choices.loader.as_ref());
        let loader = loader.map_or(LoaderKind::Fabric, |loader| loader.kind);
        let search = finding.search.read(cx);
        let filters = finding.filters.read(cx);
        Some(Query {
            text: search.text().to_string(),
            fit: None,
            what: What::Friends {
                place: finding.place,
                loaders: loaders_for(finding.place, loader, &game),
                game,
            },
            with: filters.with(),
            without: filters.without(),
            sort: search.sort(),
            offset: 0,
        })
    }

    fn search_anew(&mut self, cx: &mut Context<Self>) {
        let (Some(query), Some(finding)) = (self.finding_query(cx), &self.finding) else {
            return;
        };
        finding.results.update(cx, |results, cx| {
            if results.query() != Some(&query) {
                results.search(query, cx);
            }
        });
    }

    /// The list cannot be chosen from while other words stand in the box.
    fn mark_outdated(&mut self, cx: &mut Context<Self>) {
        let Some(finding) = &self.finding else {
            return;
        };
        let outdated = finding.search.read(cx).outdated(cx);
        finding
            .results
            .update(cx, |results, cx| results.set_outdated(outdated, cx));
    }

    /// Asks what is there by now, so that it is not offered: what is for friends
    /// only, and the server's own mods, which friends get with it.
    pub(super) fn refresh_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(server), Some(finding)) = (self.server.clone(), &mut self.finding) else {
            return;
        };
        finding.asked += 1;
        let asked = finding.asked;
        let backend = self.model.read(cx).backend().clone();
        let choices = backend.choices(&server);
        let of_server = backend.content_projects(&server, Kind::Mod);
        cx.spawn_in(window, async move |page, cx| {
            let choices = choices.await;
            let of_server = of_server.await;
            let _ = page.update_in(cx, |page, _, cx| {
                if page.server.as_ref() != Some(&server) {
                    return;
                }
                let Some(finding) = &mut page.finding else {
                    return;
                };
                if finding.asked != asked {
                    return;
                }
                let mut held = match of_server {
                    Ok(held) if finding.place == Place::Mod => held,
                    Ok(_) => HashSet::new(),
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot tell what is there");
                        HashSet::new()
                    }
                };
                if let Ok(choices) = choices {
                    let own = choices.own.into_iter().filter_map(|one| match one.from {
                        mcsm_core::friends::AddedFrom::Modrinth { project, .. } => Some(project),
                        _ => None,
                    });
                    held.extend(own);
                }
                finding.held = held;
                cx.notify();
            });
        })
        .detach();
    }

    /// Tells the results what there is and what is under way.
    pub(super) fn mark_finding(&mut self, cx: &mut Context<Self>) {
        let Some(finding) = &self.finding else {
            return;
        };
        let marks = Marks {
            held: finding.held.clone(),
            adding: finding.adding.clone(),
            busy: finding.adding.is_some(),
        };
        finding
            .results
            .update(cx, |results, cx| results.mark(marks, cx));
        if let Some((web, _)) = &finding.web {
            let busy = finding.putting || finding.adding.is_some();
            web.update(cx, |web, cx| web.mark(busy, cx));
        }
    }

    /// Puts in the best version of a project, with what it needs.
    fn add(&mut self, hit: &Found, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Some(finding) = &mut self.finding else {
            return;
        };
        if finding.adding.is_some() {
            return;
        }
        finding.adding = Some(hit.project.clone());
        let (place, title) = (finding.place, hit.title.clone());
        let made = self.model.read(cx).backend().put_found_for_friends(
            &server,
            place,
            hit.project.clone(),
            title.clone(),
        );
        cx.spawn_in(window, async move |page, cx| {
            let made = made.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_ref() != Some(&server) {
                    return;
                }
                if let Some(finding) = &mut page.finding {
                    finding.adding = None;
                }
                match made {
                    Ok(puts) if puts.is_empty() => {
                        let why = Notice::new(title, "이 서버에 맞는 것이 없습니다");
                        page.model.update(cx, |model, cx| {
                            model.fail("넣지 못했습니다", vec![why], cx);
                        });
                    }
                    Ok(puts) => {
                        let names: Vec<String> =
                            puts.iter().map(|put| put.added.title.clone()).collect();
                        let words = crate::pages::content::added(&names[..1], &names[1..]);
                        let back = Self::unput(server.clone(), puts, Vec::new());
                        page.say(words, Some(back), window, cx);
                    }
                    Err(error) => page.failed("넣지 못했습니다", &error, cx),
                }
                page.refresh_finding(window, cx);
                page.load(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The page while something is being found.
    pub(super) fn finding_view(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let finding = self.finding.as_ref()?;
        let title = format!("{} 찾기", text::name(finding.place));
        // Modrinth's count, which says nothing of CurseForge.
        let count = finding.results.read(cx).total();
        let count = count.filter(|_| !finding.curseforge);

        let page = cx.entity().downgrade();
        let back_id = SharedString::from("friends-found-back");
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
        let page = cx.entity().downgrade();
        let chosen = usize::from(finding.curseforge);
        let sources = segmented("found-source", &["Modrinth", "CurseForge"], chosen)
            .name("받는 곳")
            // It stands on the ground of the page.
            .on(Surface::Main)
            .on_select(move |ix, window, cx| {
                let _ = page.update(cx, |page, cx| page.choose_source(ix == 1, window, cx));
            });
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .mb(size::CONTENT_GAP)
            .child(back)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(size::FOUND_BETWEEN)
                    .children(count.map(|count| {
                        div()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .child(line("friends-found-count", format!("{count}개")))
                    }))
                    .child(sources),
            );
        // What is below the head comes up when the other source is chosen.
        let source = finding.curseforge;
        let arrived = arriving_in("found-source", self.server.clone(), source, window, cx);
        if let Some((web, _)) = finding.web.as_ref().filter(|_| finding.curseforge) {
            return Some(
                div()
                    .size_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .risen(arrived, size::ARRIVE)
                            .child(web.clone()),
                    )
                    .into_any_element(),
            );
        }

        let narrowing = card()
            .id("friends-found-filters")
            .test_support()
            .flex_1()
            .min_h_0()
            .p(size::FOUND_PAD)
            .pr(size::BAR_ROOM)
            .overflow_y_scroll()
            .track_scroll(&finding.narrowing)
            .child(finding.filters.clone());
        let narrowing = with_scrollbar(
            narrowing,
            "friends-found-filters-bar",
            &finding.narrowing,
            Pixels::ZERO,
        )
        .flex_none()
        .w(size::FOUND_FILTERS)
        .h_full();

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
                .child(body.risen(arrived, size::ARRIVE))
                .into_any_element(),
        )
    }
}
