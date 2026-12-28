//! Files from CurseForge, which the app cannot search: the way to its page,
//! which the browser opens, and what comes into the downloads folder from then
//! on. None of it knows of a server, so the screen of modpacks can use it as
//! the page of contents does: it takes a word for the button of a file, and
//! tells [`Chosen`] of the file that is asked for.

use std::{collections::HashSet, path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    AnyElement, Context, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{content::Kind, web_files::WebFile};
use mcsm_ui::{
    BtnStyle, IconName,
    bar::format_file_size,
    button, card,
    tokens::{StyledText as _, color, radius, size, text as style},
    with_scrollbar,
};

use crate::{backend::Backend, shell::line};

/// For how long the folder is watched after the page was opened.
const FOR: Duration = Duration::from_secs(30 * 60);

/// The page of CurseForge with the mods, plugins or data packs, or, for `None`,
/// with the modpacks.
pub(crate) fn address(kind: Option<Kind>) -> &'static str {
    match kind {
        Some(Kind::Mod) => "https://www.curseforge.com/minecraft/search?class=mc-mods",
        Some(Kind::Plugin) => "https://www.curseforge.com/minecraft/search?class=bukkit-plugins",
        Some(Kind::DataPack) => "https://www.curseforge.com/minecraft/search?class=data-packs",
        None => "https://www.curseforge.com/minecraft/search?class=modpacks",
    }
}

/// How the files that came are offered.
pub(crate) struct Offer {
    /// What the button of a file says, and the sign before it, if any.
    pub take: &'static str,
    pub sign: Option<IconName>,
    /// The size is said with the name of the file.
    pub sizes: bool,
    /// The room in the card with the way to the page, at its sides and above
    /// and below.
    pub pad: (Pixels, Pixels),
}

/// The file whose button was pressed.
pub(crate) struct Chosen(pub WebFile);

impl EventEmitter<Chosen> for Web {}

pub(crate) struct Web {
    backend: Rc<dyn Backend>,
    address: &'static str,
    offer: Offer,
    /// While the folder is watched. Dropping it gives the watching up.
    watching: Option<Task<()>>,
    /// Ends the watching. Set anew each time the page is opened.
    ending: Option<Task<()>>,
    /// What the watching that is under way, or was last, has found.
    found: Vec<WebFile>,
    /// What one before it had found, which is offered still.
    earlier: Vec<WebFile>,
    /// What was put in, which is not offered again while it is there.
    taken: HashSet<PathBuf>,
    /// Something is under way, and no file can be asked for.
    busy: bool,
    /// Of the button that opens the page.
    open: FocusHandle,
    scroll: ScrollHandle,
}

impl Web {
    pub(crate) fn new(
        backend: Rc<dyn Backend>,
        address: &'static str,
        offer: Offer,
        cx: &mut Context<Self>,
    ) -> Self {
        Web {
            backend,
            address,
            offer,
            watching: None,
            ending: None,
            found: Vec::new(),
            earlier: Vec::new(),
            taken: HashSet::new(),
            busy: false,
            open: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        }
    }

    /// Watches the downloads folder from now, for half an hour. Asked while it
    /// is watched, only the half hour begins anew: what has come stays new.
    pub(crate) fn watch(&mut self, cx: &mut Context<Self>) {
        if self.watching.is_none() {
            let mut told = self.backend.watch_downloads();
            self.earlier = self.offered().cloned().collect();
            self.found = told.borrow_and_update().clone();
            self.watching = Some(cx.spawn(async move |this, cx| {
                while told.changed().await.is_ok() {
                    let found = told.borrow_and_update().clone();
                    let told = this.update(cx, |this, cx| this.came(found, cx));
                    if told.is_err() {
                        return;
                    }
                }
                // The folder cannot be watched.
                let _ = this.update(cx, |this, cx| {
                    this.watching = None;
                    cx.notify();
                });
            }));
        }
        let half_an_hour = cx.background_executor().timer(FOR);
        self.ending = Some(cx.spawn(async move |this, cx| {
            half_an_hour.await;
            let _ = this.update(cx, |this, cx| {
                this.watching = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The finding is left for what came of it: the watching ends, and the
    /// files that are there stay.
    pub(crate) fn rest(&mut self, cx: &mut Context<Self>) {
        if self.watching.take().is_some() {
            cx.notify();
        }
        self.ending = None;
    }

    /// The screen is left: the watching ends, and no name is kept of what was
    /// seen.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        if self.watching.is_none() && self.found.is_empty() && self.earlier.is_empty() {
            return;
        }
        self.watching = None;
        self.ending = None;
        self.found = Vec::new();
        self.earlier = Vec::new();
        self.taken = HashSet::new();
        cx.notify();
    }

    fn came(&mut self, found: Vec<WebFile>, cx: &mut Context<Self>) {
        self.found = found;
        // One that is gone, and comes again, is offered again.
        let (found, earlier) = (&self.found, &self.earlier);
        self.taken
            .retain(|path| found.iter().chain(earlier).any(|file| file.path == *path));
        cx.notify();
    }

    /// The files that have their card, the last one first.
    fn offered(&self) -> impl Iterator<Item = &WebFile> {
        let earlier = self
            .earlier
            .iter()
            .filter(|old| !self.found.iter().any(|file| file.path == old.path));
        let all = self.found.iter().chain(earlier);
        all.filter(|file| !self.taken.contains(&file.path))
    }

    /// Whether something is under way.
    pub(crate) fn mark(&mut self, busy: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.busy, busy) != busy {
            cx.notify();
        }
    }

    /// These were put in.
    pub(crate) fn put_in(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        self.taken.extend(files.iter().cloned());
        cx.notify();
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.open.focus(window, cx);
    }

    fn file(&self, ix: usize, file: &WebFile, cx: &mut Context<Self>) -> AnyElement {
        let title = title_of(&file.name);
        let letter: SharedString = title
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();
        // The third colour first, as the mockup has it.
        let tile = color::SERVER_TILES[(ix + 2) % color::SERVER_TILES.len()];
        let said = match self.offer.sizes {
            true => format!("{}, {}", file.name, format_file_size(file.size)),
            false => file.name.clone(),
        };
        let web = cx.entity().downgrade();
        let chosen = file.clone();
        let take = button(
            SharedString::from(format!("web-take-{}", file.name)),
            self.offer.take,
            BtnStyle::Secondary,
        )
        .name(format!("{} {}", file.name, self.offer.take))
        .compact()
        .disabled(self.busy)
        .when_some(self.offer.sign, |button, sign| button.icon(sign))
        .on_click(move |_, _, cx| {
            let _ = web.update(cx, |_, cx| cx.emit(Chosen(chosen.clone())));
        });
        div()
            .flex()
            .flex_none()
            .gap(size::FOUND_GAP)
            .p(size::FOUND_PAD)
            .rounded(radius::CARD)
            .bg(color::CARD)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(size::FOUND_PICTURE)
                    .rounded(radius::SERVER)
                    .bg(tile)
                    .text(style::NUMBER)
                    .text_color(color::NAV)
                    .child(letter),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text(style::HEADING)
                            .truncate()
                            .child(line(("web-title", ix), title.to_string())),
                    )
                    .child(
                        div()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .truncate()
                            .child(line(("web-name", ix), said)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .items_end()
                    .justify_between()
                    .gap(size::CONTROL_GAP)
                    .child(
                        div()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .child(line(("web-just", ix), "방금 받음")),
                    )
                    .child(take),
            )
            .into_any_element()
    }
}

/// What a file is called on its card: its name up to the first `-`, where the
/// versions begin, and without its ending.
fn title_of(name: &str) -> &str {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    match stem.split_once('-') {
        Some((before, _)) if !before.is_empty() => before,
        _ => stem,
    }
}

impl Render for Web {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files: Vec<WebFile> = self.offered().cloned().collect();
        let waiting = self.watching.is_some() && files.is_empty();
        let web = cx.entity().downgrade();
        let open = button("web-open", "CurseForge 열기", BtnStyle::Secondary)
            .icon(IconName::Globe)
            .track_focus(&self.open)
            .on_click(move |_, _, cx| {
                let _ = web.update(cx, |web, cx| {
                    cx.open_url(web.address);
                    web.watch(cx);
                });
            });
        let way = card()
            .flex()
            .flex_none()
            .flex_col()
            .items_start()
            .gap(size::CONTENT_GAP)
            .px(self.offer.pad.0)
            .py(self.offer.pad.1)
            .child(
                div()
                    .text(style::HEADING)
                    .child(line("web-how", "CurseForge는 웹 페이지에서 받습니다")),
            )
            .child(open)
            .when(waiting, |way| {
                way.child(
                    div()
                        .text_color(color::DIM)
                        .child(line("web-waiting", "받은 파일을 기다리는 중")),
                )
            });
        let mut cards = Vec::with_capacity(files.len());
        for (ix, file) in files.iter().enumerate() {
            cards.push(self.file(ix, file, cx));
        }
        let area = div()
            .id("web-list")
            .test_support()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(size::FOUND_BETWEEN)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(way)
            .children(cards);
        with_scrollbar(area, "web-bar", &self.scroll, Pixels::ZERO).size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_of_each_kind_is_the_one_curseforge_has_for_it() {
        for (kind, class) in [
            (Some(Kind::Mod), "mc-mods"),
            (Some(Kind::Plugin), "bukkit-plugins"),
            (Some(Kind::DataPack), "data-packs"),
            (None, "modpacks"),
        ] {
            let page = format!("https://www.curseforge.com/minecraft/search?class={class}");
            assert_eq!(address(kind), page);
        }
    }

    #[test]
    fn a_file_is_called_by_its_name_up_to_its_versions() {
        for (name, title) in [
            ("BossArena-1.21.1-3.2.jar", "BossArena"),
            ("MoreStructures-2.1.zip", "MoreStructures"),
            ("Sky Village.mrpack", "Sky Village"),
            ("-odd-.jar", "-odd-"),
            (".jar", ""),
        ] {
            assert_eq!(title_of(name), title, "{name}");
        }
    }
}
