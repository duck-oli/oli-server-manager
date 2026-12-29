//! Putting in what is the friend's own: by files, that are let go of or picked, and by
//! finding on Modrinth and CurseForge. The parts of the finding are those of the server
//! manager. It has the place of the tabs and the list, so that the line of the server
//! stays where it is.

use std::{path::PathBuf, sync::Arc};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, SharedString, Styled as _, Subscription,
    TestSupportExt as _, Window,
    base::Button,
    component::{WindowExt as _, dialog::DialogId},
    div,
};
use mcsm_core::{
    content::{
        Kind,
        modrinth::{Found, Query, What},
    },
    friends::loaders_for,
};
use mcsm_link::{LoaderKind, Pack, Place};
use mcsm_ui::{
    BtnStyle, IconName, Rise as _, Surface, arriving_in, button, clearing, dialog,
    find::{
        CONTENT_CATEGORIES, Marks, PACK_CATEGORIES, Pressed, Results, SHADER_CATEGORIES, SearchBox,
        Searched, Typed, Words,
    },
    focus_mark, icon, keyed_focus,
    numbers::grouped,
    pointer_is_back, segmented, toast,
    tokens::{StyledText as _, color, radius, size, text},
    web::{self, Chosen, Offer, Pick, Web},
};

use crate::{
    app::{Find, Page, Tab},
    line::of_manager,
    own::List,
    pages::server::name_of,
    parts::{picked, said},
    shell::Shell,
    shown::Id,
};

/// Looking for something for one tab of one server.
pub(crate) struct Finding {
    id: Id,
    place: Place,
    search: Entity<SearchBox>,
    results: Entity<Results>,
    curseforge: bool,
    /// CurseForge's side, from the first time it is chosen.
    web: Option<(Entity<Web>, [Subscription; 2])>,
    /// The files of CurseForge that were put in last, with the number by which that is
    /// taken back.
    put: Option<(u64, Vec<PathBuf>)>,
    /// What the results were marked by last, which is not walked through anew for each
    /// word of progress.
    marked: Option<Marked>,
    _told: [Subscription; 4],
}

/// The list of the server and what the friend has, what is being put in, and whether
/// something is.
type Marked = (Option<Arc<Pack>>, Arc<List>, Option<String>, bool);

/// What Modrinth calls the pages of a kind.
pub(crate) fn section(place: Place) -> &'static str {
    match place {
        Place::Mod => "mod",
        Place::ResourcePack => "resourcepack",
        Place::Shader => "shader",
    }
}

fn categories(place: Place) -> &'static [(&'static str, &'static str)] {
    match place {
        Place::Mod => &CONTENT_CATEGORIES,
        Place::ResourcePack => &PACK_CATEGORIES,
        Place::Shader => &SHADER_CATEGORIES,
    }
}

fn curseforge(place: Place) -> &'static str {
    match place {
        Place::Mod => web::address(Some(Kind::Mod)),
        Place::ResourcePack => "https://www.curseforge.com/minecraft/search?class=texture-packs",
        Place::Shader => "https://www.curseforge.com/minecraft/search?class=shaders",
    }
}

impl Shell {
    /// What stands at the right of the tabs.
    pub(crate) fn adding_buttons(
        &self,
        id: &Id,
        place: Place,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // What fits is known only of a server that its manager tells of. Why it does not
        // is what the line says.
        let shown = self.shown(cx);
        let why = match shown.find(id) {
            Some((_, server)) if server.card.is_some() => None,
            Some((manager, _)) => of_manager(shown, manager.reach).map(|line| line.text),
            None => None,
        };
        let has_card = shown
            .find(id)
            .is_some_and(|(_, server)| server.card.is_some());
        let (put_id, find_id) = (id.clone(), id.clone());
        let put = button("put-files", "파일 넣기", BtnStyle::Secondary)
            .icon(IconName::Upload)
            .on_click(cx.listener(move |shell, _, window, cx| {
                shell.ask_files(&put_id, place, window, cx);
            }));
        let find = button(
            "find",
            format!("{} 찾기", name_of(place)),
            BtnStyle::Secondary,
        )
        .icon(IconName::Search)
        .track_focus(&self.server.find)
        .disabled(!has_card)
        .on_click(cx.listener(move |shell, _, window, cx| {
            shell.open_finding(&find_id, place, window, cx);
        }));
        let find = match why {
            Some(why) => find.reason(why),
            None => find,
        };
        div()
            .flex()
            .flex_none()
            .gap(size::CONTROL_GAP)
            .child(put)
            .child(find)
            .into_any_element()
    }

    // Files.

    /// Puts these in. Those that came from CurseForge are not offered there any more.
    pub(crate) fn put_files(
        &self,
        id: &Id,
        place: Place,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        let (desk, id) = (self.launcher.read(cx).desk().clone(), id.clone());
        cx.spawn(async move |shell, cx| {
            let (put, number) = desk.put_mine(&id, place, files).await;
            let _ = shell.update(cx, |shell, cx| {
                let Some(finding) = &mut shell.server.finding else {
                    return;
                };
                if let Some((web, _)) = finding.web.as_ref().filter(|_| finding.id == id) {
                    web.update(cx, |web, cx| web.put_in(&put, cx));
                    finding.put = number.map(|number| (number, put));
                }
            });
        })
        .detach();
    }

    /// Takes back what was told with this number.
    pub(crate) fn take_back(&mut self, number: u64, cx: &mut Context<Self>) {
        let desk = self.launcher.read(cx).desk().clone();
        cx.spawn(async move |shell, cx| {
            if !desk.take_back(number).await {
                return;
            }
            let _ = shell.update(cx, |shell, cx| {
                if let Some(finding) = &mut shell.server.finding
                    && let Some((_, files)) = finding.put.take_if(|(of, _)| *of == number)
                    && let Some((web, _)) = &finding.web
                {
                    web.update(cx, |web, cx| web.give_back(&files, cx));
                }
            });
        })
        .detach();
    }

    /// The window for files: where to let them go, and the button that picks them. They go
    /// into the server and the kind it was opened for.
    fn ask_files(&self, id: &Id, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let zone = cx.new(|_| Zone {
            shell,
            id: id.clone(),
            place,
            dialog: None,
        });
        let body = zone.clone();
        let opened = dialog(format!("{} 파일 넣기", name_of(place)))
            .cancel_label("닫기")
            .body(move |_, _| body.clone())
            .open(window, cx);
        zone.update(cx, |zone, _| zone.dialog = Some(opened));
    }

    // Finding.

    pub(crate) fn open_finding(
        &mut self,
        id: &Id,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name_of(place);
        let desk = self.launcher.read(cx).desk().clone();
        let search = cx.new(|cx| SearchBox::new(format!("{name} 이름으로 찾기"), window, cx));
        let words = Words {
            add: "넣기",
            adding: "넣는 중",
            added: "넣음",
            icon: Some(IconName::Plus),
        };
        let input = search.read(cx).input();
        let results = cx.new(|cx| {
            let mut results = Results::new(desk, words, categories(place), section(place), cx);
            results.set_search_box(input);
            results.set_nothing("맞는 것이 없습니다");
            results
        });
        let told = [
            cx.subscribe(&search, |shell, _, _: &Searched, cx| shell.search_anew(cx)),
            cx.subscribe(&search, |shell, _, _: &Typed, cx| shell.mark_outdated(cx)),
            cx.subscribe(&results, |shell, _, pressed: &Pressed, cx| {
                shell.put_found(&pressed.0, cx);
            }),
            // For the count beside the name.
            cx.observe(&results, |_, _, cx| cx.notify()),
        ];
        search.update(cx, |search, cx| search.focus(window, cx));
        self.server.finding = Some(Finding {
            id: id.clone(),
            place,
            search,
            results,
            curseforge: false,
            web: None,
            put: None,
            marked: None,
            _told: told,
        });
        self.search_anew(cx);
        self.mark_finding(cx);
        cx.notify();
    }

    /// Begins to look for something on the page that is in front, as `--demo` shows it.
    pub(crate) fn show_finding(&mut self, find: Find, window: &mut Window, cx: &mut Context<Self>) {
        let launcher = self.launcher.read(cx);
        let (Page::Server(id), Tab::Content(place)) = (launcher.page().clone(), launcher.tab())
        else {
            return;
        };
        self.open_finding(&id, place, window, cx);
        self.choose_source(find != Find::Modrinth, window, cx);
        let web = self.server.finding.as_ref();
        let web = web.and_then(|finding| finding.web.as_ref());
        if let (Find::Watching, Some((web, _))) = (find, web) {
            web.update(cx, |web, cx| web.watch(cx));
        }
    }

    pub(crate) fn close_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.server.finding.take().is_some() {
            self.server.find.focus(window, cx);
            cx.notify();
        }
    }

    /// Esc: takes the words out of the box first, and closes the finding once there are none.
    pub(crate) fn leave_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // CurseForge's side has no box.
        let finding = self.server.finding.as_ref().filter(|it| !it.curseforge);
        let clear = finding.and_then(|it| clearing(&it.search.read(cx).input(), cx));
        match clear {
            Some(clear) => clear(window, cx),
            None => self.close_finding(window, cx),
        }
    }

    /// Ends the finding once another page is in front, and tells it what there is.
    pub(crate) fn follow_finding(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(finding) = &self.server.finding else {
            return;
        };
        let launcher = self.launcher.read(cx);
        let is_here = *launcher.page() == Page::Server(finding.id.clone())
            && launcher.tab() == Tab::Content(finding.place);
        if !is_here {
            self.server.finding = None;
            cx.notify();
            return;
        }
        // The server can have another version of the game by now.
        self.search_anew(cx);
        self.mark_finding(cx);
    }

    /// Searches for what fits the server, unless that was searched for last.
    fn search_anew(&mut self, cx: &mut Context<Self>) {
        let Some(finding) = &self.server.finding else {
            return;
        };
        let shown = self.shown(cx);
        let card = shown
            .find(&finding.id)
            .and_then(|(_, one)| one.card.clone());
        // While its manager is away the list stays as it is.
        let Some(card) = card else {
            return;
        };
        // A server without mods is played on with Fabric once the friend has some.
        let loader = card.loader.map_or(LoaderKind::Fabric, |it| it.kind);
        let loaders = match finding.place {
            Place::Mod => loaders_for(Place::Mod, loader, &card.game),
            Place::ResourcePack | Place::Shader => Vec::new(),
        };
        let search = finding.search.read(cx);
        let query = Query {
            text: search.text().to_string(),
            fit: None,
            what: What::Friends {
                place: finding.place,
                loaders,
                game: card.game,
            },
            with: Vec::new(),
            without: Vec::new(),
            sort: search.sort(),
            offset: 0,
        };
        let outdated = search.outdated(cx);
        finding.results.update(cx, |results, cx| {
            if results.query() != Some(&query) {
                results.search(query, cx);
            }
            results.set_outdated(outdated, cx);
        });
    }

    /// The list cannot be chosen from while other words stand in the box.
    fn mark_outdated(&mut self, cx: &mut Context<Self>) {
        if let Some(finding) = &self.server.finding {
            let outdated = finding.search.read(cx).outdated(cx);
            finding
                .results
                .update(cx, |results, cx| results.set_outdated(outdated, cx));
        }
    }

    /// Tells the results what there is and what is under way.
    fn mark_finding(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown(cx);
        let Some(finding) = &mut self.server.finding else {
            return;
        };
        let Some(of) = shown.of.get(&finding.id) else {
            return;
        };
        let busy = of.adding.is_some();
        let by = (of.pack.clone(), of.mine.clone(), of.adding.clone(), busy);
        if finding.marked.as_ref() != Some(&by) {
            let marks = Marks {
                held: of.projects(finding.place).into_keys().collect(),
                adding: of.adding.clone(),
                busy,
            };
            finding
                .results
                .update(cx, |results, cx| results.mark(marks, cx));
        }
        finding.marked = Some(by);
        if let Some((web, _)) = &finding.web {
            web.update(cx, |web, cx| web.mark(busy, cx));
        }
    }

    fn put_found(&mut self, hit: &Found, cx: &mut Context<Self>) {
        if let Some(finding) = &self.server.finding {
            let desk = self.launcher.read(cx).desk();
            desk.put_found(&finding.id, finding.place, hit);
        }
    }

    fn choose_source(&mut self, curseforge: bool, window: &mut Window, cx: &mut Context<Self>) {
        let desk = self.launcher.read(cx).desk().clone();
        let Some(finding) = &mut self.server.finding else {
            return;
        };
        if finding.curseforge == curseforge {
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
            let address = self::curseforge(finding.place);
            let web = cx.new(|cx| Web::new(desk, address, offer, window, cx));
            let chosen = cx.subscribe(&web, |shell, _, chosen: &Chosen, cx| {
                let Some(finding) = &shell.server.finding else {
                    return;
                };
                let (id, place) = (finding.id.clone(), finding.place);
                shell.put_files(&id, place, vec![chosen.0.path.clone()], cx);
            });
            let picks = cx.subscribe(&web, |shell, _, _: &Pick, cx| shell.pick_found(cx));
            web.update(cx, |web, _| web.let_pick());
            finding.web = Some((web, [chosen, picks]));
        } else if let (true, Some((web, _))) = (curseforge, &finding.web) {
            // What is gone meanwhile has no card.
            web.update(cx, |web, cx| web.look(cx));
        }
        cx.notify();
    }

    /// The friend picks what came into another folder than that of the downloads.
    fn pick_found(&mut self, cx: &mut Context<Self>) {
        let Some(finding) = &self.server.finding else {
            return;
        };
        let (id, place) = (finding.id.clone(), finding.place);
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("넣기".into()),
        });
        cx.spawn(async move |shell, cx| {
            let picked = self::picked(picked.await);
            let _ = shell.update(cx, |shell, cx| match picked {
                Ok(files) => shell.put_files(&id, place, files, cx),
                Err(said) => shell.say(said, cx),
            });
        })
        .detach();
    }

    /// What is in place of the tabs and the list while something is looked for.
    pub(crate) fn finding_view(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let finding = self.server.finding.as_ref()?;
        let back_id = SharedString::from("found-back");
        let focus = keyed_focus(&back_id.clone().into(), window, cx);
        let back = Button::new(back_id)
            .track_focus(&focus)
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
            .child(format!("{} 찾기", name_of(finding.place)))
            .children(focus_mark(&focus, radius::CONTROL, window))
            .on_click(cx.listener(|shell, _, window, cx| shell.close_finding(window, cx)));
        // Modrinth's count, which says nothing of CurseForge.
        let count = finding.results.read(cx).total();
        let count = count.filter(|_| !finding.curseforge);
        let shell = cx.entity().downgrade();
        let chosen = usize::from(finding.curseforge);
        let sources = segmented("found-source", &["Modrinth", "CurseForge"], chosen)
            .name("찾을 곳")
            .on(Surface::Main)
            .on_select(move |at, window, cx| {
                let _ = shell.update(cx, |shell, cx| shell.choose_source(at == 1, window, cx));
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
                    .gap(size::CONTENT_ROW_GAP)
                    .children(count.map(|count| {
                        div()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            .child(said("found-count", format!("{}개", grouped(count.into()))))
                    }))
                    .child(sources),
            );
        let (of, source) = (finding.id.clone(), finding.curseforge);
        let arrived = arriving_in("found-source", of, source, window, cx);
        let below = match finding.web.as_ref().filter(|_| finding.curseforge) {
            Some((web, _)) => web.clone().into_any_element(),
            None => div()
                .size_full()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(size::CONTENT_GAP)
                .child(finding.search.clone())
                .child(div().flex_1().min_h_0().child(finding.results.clone()))
                .into_any_element(),
        };
        Some(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .risen(arrived, size::ARRIVE)
                        .child(below),
                )
                .into_any_element(),
        )
    }
}

/// Where files are let go of, in the window for them.
struct Zone {
    shell: gpui_kit::WeakEntity<Shell>,
    id: Id,
    place: Place,
    dialog: Option<DialogId>,
}

impl Zone {
    /// Closes the window and has the files put in.
    fn hand_over(&mut self, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
        let _ = self.shell.update(cx, |shell, cx| {
            shell.put_files(&self.id, self.place, files, cx);
        });
    }

    fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("넣기".into()),
        });
        cx.spawn_in(window, async move |zone, cx| {
            let picked = self::picked(picked.await);
            let _ = zone.update_in(cx, |zone, window, cx| match picked {
                Ok(files) => zone.hand_over(files, window, cx),
                Err(said) => toast(said).show(window, cx),
            });
        })
        .detach();
    }
}

impl gpui_kit::Render for Zone {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("put-zone")
            .test_support()
            .flex()
            .flex_col()
            .items_center()
            .gap(size::PUT_GAP)
            .py(size::PUT_PAD_Y)
            .px(size::PUT_PAD_X)
            .rounded(radius::CARD)
            .bg(color::MAIN)
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAISED))
            .on_drop(cx.listener(|zone, dropped: &ExternalPaths, window, cx| {
                zone.hand_over(dropped.paths().to_vec(), window, cx);
            }))
            .child(
                div()
                    .text(text::LABEL)
                    .child(said("put-words", "파일을 여기에 놓으세요")),
            )
            .child(
                button("put-pick", "파일 고르기", BtnStyle::Secondary)
                    .on_click(cx.listener(|zone, _, window, cx| zone.pick(window, cx))),
            )
    }
}
