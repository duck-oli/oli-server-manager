//! Finding on Modrinth: the box a name is typed into, the categories that
//! narrow the search, and what was found. None of the three knows of a server,
//! so the screen of modpacks can use them as the page of contents does, whose
//! own part is here.

use std::{collections::HashSet, path::PathBuf};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window, base::Button, div,
};
use mcsm_core::{
    Result,
    content::{
        Edit, ItemId, Kind, fit,
        modrinth::{Found, Page, Query, What},
    },
    web_files::WebFile,
};
use mcsm_ui::{
    IconName, Rise as _, Surface, arriving_in, card, checkbox,
    find::{Finds, Fut},
    focus_mark, icon, keyed_focus,
    numbers::grouped,
    segmented,
    tokens::{StyledText as _, color, radius, size, text as style},
    web::Downloads,
    with_scrollbar,
};

pub(crate) use mcsm_ui::find::{
    CONTENT_CATEGORIES, Filters, Marks, Narrowed, Pressed, Results, SearchBox, Searched, Typed,
    Words,
};

use tokio::sync::watch;

use super::{
    ContentPage, Said,
    put::Source,
    text,
    web::{self, Chosen, Offer, Web},
};
use crate::{
    backend::Backend,
    messages::{Notice, kind_of},
    pages::{object, toward},
    shell::{kind_name, line},
};

impl Finds for dyn Backend {
    fn search(&self, query: Query) -> Fut<Result<Page>> {
        self.search_content(query)
    }

    fn picture(&self, url: String) -> Fut<Result<Vec<u8>>> {
        self.content_icon(url)
    }
}

impl Downloads for dyn Backend {
    fn watch(&self) -> watch::Receiver<Vec<WebFile>> {
        self.watch_downloads()
    }

    fn gone(&self, files: Vec<PathBuf>) -> Fut<Vec<PathBuf>> {
        self.gone_files(files)
    }
}

/// Finding as the page of contents does it: for its server and its tab.
pub(super) struct Finding {
    pub(super) kind: Kind,
    search: Entity<SearchBox>,
    filters: Entity<Filters>,
    /// The scroll of the card of what narrows the search.
    narrowing: ScrollHandle,
    pub(super) results: Entity<Results>,
    /// Whether CurseForge is chosen, whose view is in place of the search.
    curseforge: bool,
    /// What CurseForge's side has going, from the first time it is chosen: it
    /// goes on while Modrinth is looked at.
    web: Option<(Entity<Web>, Subscription)>,
    only_fit: bool,
    /// The projects that are there or wait to be, as far as was told.
    pub(super) held: HashSet<String>,
    /// The one that was asked for last.
    adding: Option<String>,
    /// The number of the latest question about `held`.
    asked: u64,
    _told: [Subscription; 5],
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
            icon: Some(IconName::Plus),
        };
        let section = text::section(kind);
        let results = cx.new(|cx| Results::new(backend, words, &CONTENT_CATEGORIES, section, cx));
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
            narrowing: ScrollHandle::new(),
            results,
            curseforge: false,
            web: None,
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

    /// Looks for more on CurseForge, or on Modrinth again. What was watched
    /// for and has come on CurseForge's side goes on until the page is left.
    pub(super) fn choose_source(
        &mut self,
        curseforge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend = self.model.read(cx).backend().clone();
        let Some(finding) = &mut self.finding else {
            return;
        };
        if curseforge == finding.curseforge {
            return;
        }
        finding.curseforge = curseforge;
        if curseforge && finding.web.is_none() {
            let offer = Offer {
                take: "넣기",
                sign: Some(IconName::Plus),
                sizes: false,
                pad: (size::WEB_PAD_X, size::WEB_PAD_Y),
            };
            let address = web::address(Some(finding.kind));
            let web = cx.new(|cx| Web::new(backend, address, offer, window, cx));
            let chosen = cx.subscribe_in(&web, window, |page, _, chosen: &Chosen, window, cx| {
                page.put_own(vec![Source::Path(chosen.0.path.clone())], window, cx);
            });
            finding.web = Some((web, chosen));
        } else if let (true, Some((web, _))) = (curseforge, &finding.web) {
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

    /// The putting of these files was taken back: each is offered again.
    pub(super) fn give_back_to_web(&self, files: &[PathBuf], cx: &mut Context<Self>) {
        if let Some(web) = self.web() {
            web.update(cx, |web, cx| web.give_back(files, cx));
        }
    }

    pub(super) fn close_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if let Some((web, _)) = &finding.web {
            web.update(cx, |web, cx| web.mark(busy, cx));
        }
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

    /// Asks what putting in the best version of a project takes, or what
    /// changing the file that is named in `version` to another takes, asks
    /// about what speaks against it, and puts it in.
    pub(super) fn put_in(
        &mut self,
        kind: Kind,
        project: String,
        version: Option<(ItemId, String)>,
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
        let chosen = match &version {
            None => backend.choose_content(&server, kind, project.clone(), None),
            Some((at, to)) => backend.choose_content_over(&server, kind, at.clone(), to.clone()),
        };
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
                            names: vec![name.clone()],
                            along: choice.along.clone(),
                            found: Some(project.clone()),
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
        if let Some((web, _)) = finding.web.as_ref().filter(|_| finding.curseforge) {
            web.update(cx, |web, cx| web.focus(window, cx));
            cx.notify();
            return true;
        }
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
        // Modrinth's count, which says nothing of CurseForge.
        let count = finding.results.read(cx).total();
        let count = count.filter(|_| !finding.curseforge);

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
                            .child(line("found-count", format!("{}개", grouped(count.into()))))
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
                            .flex()
                            .flex_col()
                            .risen(arrived, size::ARRIVE)
                            // What is looked at of a file that came, with the way out.
                            .child(self.putting_card(cx))
                            .child(div().flex_1().min_h_0().child(web.clone())),
                    )
                    .into_any_element(),
            );
        }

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
            .test_support()
            .flex_1()
            .min_h_0()
            .p(size::FOUND_PAD)
            .pr(size::BAR_ROOM)
            .overflow_y_scroll()
            .track_scroll(&finding.narrowing)
            .child(
                div()
                    .mb(size::CONTROL_GAP)
                    .text(style::HEADING)
                    .child(line("found-fitting", "서버와 맞추기")),
            )
            .child(only)
            .child(finding.filters.clone());
        let narrowing = with_scrollbar(
            narrowing,
            "found-filters-bar",
            &finding.narrowing,
            // The padding scrolls with the rest: an inset would draw a bar
            // also where everything fits.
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

#[cfg(test)]
mod tests {
    use gpui_kit::{
        TestAppContext, VisualTestContext,
        test::{TestQueryExt as _, TestWindowExt as _},
    };
    use mcsm_core::content::{
        Kind,
        modrinth::{Sort, What},
    };

    use std::{rc::Rc, time::SystemTime};

    use super::*;
    use crate::{backend::Backend, demo::DemoBackend};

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
