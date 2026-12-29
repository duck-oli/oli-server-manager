//! The players of the chosen server: a tab for each list and one for everyone,
//! and in it a line for each. What changes them goes to the model, which sees
//! it through. The lists are read anew every few seconds while the page is in
//! front in a window that is seen, and every answer is of the server it was
//! asked about.

mod add;
mod asked;
mod ban;
pub(crate) mod menu;
mod row;
pub(crate) mod text;
mod whitelist;
mod window;

use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Point, Render,
    Role, ScrollHandle, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TestSupportExt as _, UniformListScrollHandle, Window,
    component::input::InputEvent, div, point, prelude::FluentBuilder as _, px, uniform_list,
};
use mcsm_core::{
    people::{People, Person, lists::IpBan, lists::List},
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Rise as _, Surface, TabItem, ToastId, arriving_in, button,
    card, close_toast, focus_mark, tabs, text_input, toast,
    tokens::{StyledText as _, color, motion, radius, size, text as style},
    with_scrollbar,
};

use crate::{
    app::{AppModel, Line, Page, PeopleDemo},
    messages::{Notice, explain, kind_of},
    pages::{clearing, nothing_found, nothing_yet},
    shell::line,
};

pub const TITLE: &str = "유저";

/// How often the lists are read while the page is in front: the server and
/// others write them.
const EVERY: Duration = Duration::from_secs(5);
/// More people than this, and they can be looked for by name.
const SEARCH_ABOVE: usize = 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    All,
    Ops,
    Allowed,
    Banned,
}

impl Tab {
    const EACH: [Tab; 4] = [Tab::All, Tab::Ops, Tab::Allowed, Tab::Banned];

    fn name(self) -> &'static str {
        match self {
            Tab::All => "모두",
            Tab::Ops => "OP",
            Tab::Allowed => "화이트리스트",
            Tab::Banned => "밴",
        }
    }

    fn has(self, person: &Person) -> bool {
        match self {
            Tab::All => true,
            Tab::Ops => person.op.is_some(),
            Tab::Allowed => person.allowed,
            Tab::Banned => person.ban.is_some(),
        }
    }

    /// The lists this tab is of, whose files it says when they cannot be read.
    fn lists(self) -> &'static [List] {
        match self {
            Tab::All => &[],
            Tab::Ops => &[List::Ops],
            Tab::Allowed => &[List::Whitelist],
            Tab::Banned => &[List::Banned, List::BannedIps],
        }
    }
}

/// What a line is of.
enum Shown<'a> {
    Person(&'a Person),
    /// A banned address, which is only among the bans.
    Address(&'a IpBan),
}

impl Shown<'_> {
    fn name(&self) -> &str {
        match self {
            Shown::Person(person) => &person.name,
            Shown::Address(ban) => &ban.ip,
        }
    }

    /// Tells this line from every other, also from one of the same name.
    fn key(&self) -> String {
        match self {
            Shown::Person(person) => {
                let number = person.uuid.map(|uuid| uuid.to_string());
                format!("{}/{}", person.name, number.unwrap_or_default())
            }
            Shown::Address(ban) => format!("ip/{}", ban.ip),
        }
    }

    /// What the keyboard keeps of the line it stands at.
    fn place(&self) -> (String, Line) {
        (self.key(), self.line())
    }

    /// What is changed when this line is.
    fn line(&self) -> Line {
        match self {
            Shown::Person(person) => Line::Player(person.name.clone()),
            Shown::Address(ban) => Line::Address(ban.ip.clone()),
        }
    }
}

pub struct PeoplePage {
    model: Entity<AppModel>,
    /// The chosen server, if it could be read.
    server: Option<String>,
    /// The tab that was chosen for each server.
    chosen: HashMap<String, Tab>,
    /// What was read last: `None` before the first answer.
    read: Option<Result<People, Notice>>,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    asked: u64,
    reading: bool,
    /// Something changed while a reading was under way.
    again: bool,
    /// Reads anew from time to time, while the page is in front and its window
    /// is seen.
    ticking: Option<Task<()>>,
    /// What the model last counted of changes.
    seen_changes: u64,
    /// Who was there at the last look, and what the server did.
    seen_there: (Vec<String>, Option<std::mem::Discriminant<RunState>>),
    search: Entity<InputState>,
    _search_heard: Subscription,
    /// The line the keyboard stands at, by what tells it from the others and
    /// by what is changed with it.
    cursor: Option<(String, Line)>,
    focus: FocusHandle,
    /// Of the tab that is chosen.
    tab_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Of the card of those who came and are not on the whitelist.
    asked_scroll: ScrollHandle,
    /// Where what stands at the right of each line that was drawn is.
    places: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// The notice of what was done last.
    toast: Option<Notified>,
}

/// A notice of what was done, as the page keeps it.
struct Notified {
    server: String,
    id: ToastId,
    /// How many changes of the server had been begun when it offered a way
    /// back: `None` if it offers none.
    way_back_of: Option<u64>,
}

impl PeoplePage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        // Files can be changed in Explorer meanwhile.
        cx.observe_window_activation(window, |page, window, cx| {
            if page.ticking.is_some() && window.is_window_active() {
                page.load(window, cx);
            }
        })
        .detach();
        // A control of a line can go while it has the focus: its line goes.
        cx.on_focus_lost(window, Self::focus_lost).detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("이름 찾기"));
        let heard = cx.subscribe(&search, |page, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                page.back_to_top();
                cx.notify();
            }
        });
        let mut page = PeoplePage {
            model,
            server: None,
            chosen: HashMap::new(),
            read: None,
            asked: 0,
            reading: false,
            again: false,
            ticking: None,
            seen_changes: 0,
            seen_there: (Vec::new(), None),
            asked_scroll: ScrollHandle::new(),
            search,
            _search_heard: heard,
            cursor: None,
            focus: cx.focus_handle().tab_stop(true),
            tab_focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            places: Rc::default(),
            toast: None,
        };
        page.sync(window, cx);
        page
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let said = self
            .model
            .update(cx, |model, _| model.take_said_of_people());
        let model = self.model.read(cx);
        let page = model.page();
        let front = page == Page::Users;
        let selected = model.selected().filter(|item| item.view().is_some());
        let server = selected.map(|item| item.id.clone());
        let there = selected
            .and_then(|item| item.view())
            .map_or_else(Default::default, |view| {
                let names = view.overview.players.names.clone();
                (names, Some(std::mem::discriminant(&view.state)))
            });
        let changes = model.people_changes();
        let seen = model.window_seen();
        // A way back goes with a new change, and with the server starting or
        // stopping.
        let is_past = self.toast.as_ref().is_some_and(|toast| {
            toast.way_back_of.is_some_and(|begun| {
                begun != model.people_begun(&toast.server)
                    || model.people_held(&toast.server).is_some()
            })
        });

        let other = server != self.server;
        if other {
            self.server = server;
            self.read = None;
            self.asked += 1;
            self.reading = false;
            self.again = false;
            self.back_to_top();
            self.search
                .update(cx, |search, cx| search.set_value("", window, cx));
        }
        // Nor does a notice stay over another server.
        let elsewhere = self.toast.as_ref().is_some_and(|toast| {
            let over = self.server.as_ref();
            over != Some(&toast.server)
        });
        if (is_past || elsewhere)
            && let Some(toast) = self.toast.take()
        {
            close_toast(toast.id, window, cx);
        }

        // Nothing is read for a window that is minimized: it is read anew at
        // once when it is back, as when the page is opened.
        let read = front && seen;
        let opened = read && (other || self.ticking.is_none());
        let is_new = there != self.seen_there || changes != self.seen_changes;
        self.seen_there = there;
        self.seen_changes = changes;
        if !read {
            self.ticking = None;
        } else if opened {
            self.ticking = Some(Self::tick(window, cx));
        }
        if read && (opened || is_new) {
            self.load(window, cx);
        }

        if front
            && self.server.is_some()
            && self
                .model
                .update(cx, |model, _| model.take_whitelist_asked())
        {
            self.show_whitelist(cx);
        }

        // What was done can be told of from here or from the overview.
        if let Some(said) = said
            && matches!(page, Page::Users | Page::Overview)
            && self.server.as_ref() == Some(&said.server)
        {
            self.say(said, window, cx);
        }
        cx.notify();
    }

    fn tick(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |page, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let asked = page.update_in(cx, |page, window, cx| page.load(window, cx));
                if asked.is_err() {
                    break;
                }
            }
        })
    }

    /// Reads the people of the server anew.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        // Not for a page that is not seen: it is read when it is seen again,
        // and what waited for a reading to end is not begun after it.
        let model = self.model.read(cx);
        if model.page() != Page::Users || !model.window_seen() {
            self.again = false;
            return;
        }
        if self.reading {
            self.again = true;
            return;
        }
        self.reading = true;
        self.asked += 1;
        let asked = self.asked;
        let people = self.model.read(cx).backend().people(&server);
        cx.spawn_in(window, async move |page, cx| {
            let people = people.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked != asked {
                    return;
                }
                page.reading = false;
                let people = people.map_err(|error| {
                    tracing::warn!(kind = kind_of(&error), "cannot read the players");
                    explain(&error)
                });
                // Where the list has the keyboard, it is at a line even if none
                // was chosen: that of the top.
                if page.cursor.is_none() && page.focus.contains_focused(window, cx) {
                    let first = page.shown(cx).first().map(Shown::place);
                    page.cursor = first;
                }
                let was_at = page.cursor_place(cx);
                // Most readings find what was there: nothing is drawn for them.
                let is_other = take(&mut page.read, people);
                if is_other {
                    if page.people().is_some() {
                        page.keep_cursor_by(was_at, cx);
                    }
                    page.places.borrow_mut().clear();
                }
                if std::mem::take(&mut page.again) {
                    page.load(window, cx);
                }
                page.show_demo(window, cx);
                if is_other {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Says what was done, with the way back.
    fn say(&mut self, said: crate::app::Said, window: &mut Window, cx: &mut Context<Self>) {
        let mut shown = toast(said.words);
        let read = self.model.read(cx);
        let begun = read.people_begun(&said.server);
        // None is offered to a server that is starting or stopping by now.
        let back = said
            .back
            .filter(|_| read.people_held(&said.server).is_none());
        let way_back_of = back.as_ref().map(|_| begun);
        if let Some((line, way)) = back {
            let (model, server) = (self.model.clone(), said.server.clone());
            let page = cx.entity().downgrade();
            shown = shown.action("되돌리기", move |_, cx| {
                // The notice closes itself.
                let _ = page.update(cx, |page, _| page.toast = None);
                model.update(cx, |model, cx| {
                    model.take_back_player(&server, line.clone(), way.clone(), cx);
                });
            });
        }
        let number = shown.show_numbered(window, cx);
        self.toast = number.map(|id| Notified {
            server: said.server,
            id,
            way_back_of,
        });
    }

    /// Gives the focus that nothing has to the list, or to the tab if there is
    /// no line in it.
    fn focus_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).page() != Page::Users || !matches!(self.read, Some(Ok(_))) {
            return;
        }
        let to = if self.shown(cx).is_empty() {
            &self.tab_focus
        } else {
            &self.focus
        };
        to.focus(window, cx);
        cx.notify();
    }

    fn tab(&self) -> Tab {
        let chosen = self.server.as_ref().and_then(|id| self.chosen.get(id));
        chosen.copied().unwrap_or_default()
    }

    fn people(&self) -> Option<&People> {
        self.read.as_ref()?.as_ref().ok()
    }

    fn is_unread(&self, list: List) -> bool {
        self.people()
            .is_some_and(|people| people.unread.contains(&list))
    }

    fn has_search(&self) -> bool {
        self.people()
            .is_some_and(|people| people.persons.len() > SEARCH_ABOVE)
    }

    /// The lists of whose files a tab says that they cannot be read: its own,
    /// and among everyone, with no one to show, those that would name someone.
    fn lists_of(&self, tab: Tab) -> &'static [List] {
        match tab {
            Tab::All if self.of(tab).next().is_none() => {
                &[List::Ops, List::Whitelist, List::Banned]
            }
            _ => tab.lists(),
        }
    }

    /// Whether something of what a tab shows is not known.
    fn is_unknown(&self, tab: Tab) -> bool {
        let lists = self.lists_of(tab).iter();
        lists.copied().any(|list| self.is_unread(list))
    }

    /// The lines of a tab, whatever is looked for.
    fn of(&self, tab: Tab) -> impl Iterator<Item = Shown<'_>> {
        let people = self.people();
        let persons = people.map_or(&[][..], |people| &people.persons);
        let ips = people.map_or(&[][..], |people| &people.banned_ips);
        let ips = ips.iter().filter(move |_| tab == Tab::Banned);
        persons
            .iter()
            .filter(move |person| tab.has(person))
            .map(Shown::Person)
            .chain(ips.map(Shown::Address))
    }

    /// The lines that are seen.
    fn shown(&self, cx: &App) -> Vec<Shown<'_>> {
        // What is typed into a field that is not there looks for nothing.
        let query = match self.has_search() {
            true => self.search.read(cx).value().trim().to_lowercase(),
            false => String::new(),
        };
        self.of(self.tab())
            .filter(|line| line.name().to_lowercase().contains(&query))
            .collect()
    }

    /// The next line that is looked at is the first one.
    fn back_to_top(&mut self) {
        self.cursor = None;
        self.scroll = UniformListScrollHandle::new();
        self.places.borrow_mut().clear();
    }

    // What the user does

    fn choose_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if let Some(server) = &self.server {
            self.chosen.insert(server.clone(), tab);
        }
        self.back_to_top();
        cx.notify();
    }

    /// The tab of the whitelist, of the server that is shown.
    fn show_whitelist(&mut self, cx: &mut Context<Self>) {
        self.choose_tab(Tab::Allowed, cx);
    }

    /// The keyboard goes on from the line the mouse was last on.
    fn point_at(&mut self, key: &str, cx: &mut Context<Self>) {
        let lines = self.shown(cx);
        let line = lines.iter().find(|line| line.key() == key);
        if let Some(place) = line.map(Shown::place) {
            self.cursor = Some(place);
            cx.notify();
        }
    }

    /// Opens the menu of the line `key` at `place`, or below its ⋯.
    fn open_menu(
        &mut self,
        key: &str,
        place: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let below = self.places.borrow().get(key).map(|at| {
            let left = at.right() - size::CONTEXT_MENU;
            point(left, at.bottom() + size::CONTENT_MENU_GAP)
        });
        let lines = self.shown(cx);
        let (Some(place), Some(line), Some(server), Some(people)) = (
            place.or(below),
            lines.iter().find(|line| line.key() == key),
            self.server.as_deref(),
            self.people(),
        ) else {
            return;
        };
        let unread = &people.unread;
        match line {
            Shown::Person(person) => {
                menu::open(&self.model, server, person, unread, place, window, cx);
            }
            Shown::Address(ban) => {
                menu::open_address(&self.model, server, &ban.ip, unread, place, window, cx);
            }
        }
    }

    /// The line the keyboard stands at: the first until another is chosen.
    fn cursor_at(&self, lines: &[Shown<'_>]) -> usize {
        self.find_cursor(lines).unwrap_or(0)
    }

    /// Where the line is that the keyboard stands at: the very one, or else the
    /// one of the same name, whose number was learned or changed meanwhile.
    fn find_cursor(&self, lines: &[Shown<'_>]) -> Option<usize> {
        let (key, line) = self.cursor.as_ref()?;
        let same = lines.iter().position(|shown| shown.key() == *key);
        same.or_else(|| lines.iter().position(|shown| shown.line() == *line))
    }

    /// Which line of the tab the cursor is at, if it was put at one.
    fn cursor_place(&self, cx: &App) -> Option<usize> {
        self.find_cursor(&self.shown(cx))
    }

    /// Stays with who the cursor is at, or moves on to the neighbour of a line
    /// that is gone.
    fn keep_cursor_by(&mut self, was_at: Option<usize>, cx: &App) {
        let lines = self.shown(cx);
        let last = lines.len().checked_sub(1);
        let at = self
            .find_cursor(&lines)
            .or_else(|| Some(was_at?.min(last?)));
        // What is not among the lines and never was is kept: a search or a tab
        // can bring it back.
        if let Some(place) = at.and_then(|at| lines.get(at)).map(Shown::place) {
            self.cursor = Some(place);
        }
    }

    fn move_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        let place = self.shown(cx).get(ix).map(Shown::place);
        if let Some(place) = place {
            self.cursor = Some(place);
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A control of a line takes its own keys.
        if !self.focus.is_focused(window) {
            return;
        }
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let lines = self.shown(cx);
        let Some(last) = lines.len().checked_sub(1) else {
            return;
        };
        let at = self.cursor_at(&lines);
        let place = lines[at].place();
        let line = place.0.clone();
        drop(lines);
        let menu = key == "menu" || (key == "f10" && held.shift);
        if held.modified() && !menu {
            return;
        }
        match key {
            "up" => self.move_to(at.saturating_sub(1), cx),
            "down" => self.move_to((at + 1).min(last), cx),
            "home" => self.move_to(0, cx),
            "end" => self.move_to(last, cx),
            _ if menu || key == "enter" => {
                // The keyboard is at this line now, also if none was chosen.
                self.cursor = Some(place);
                self.open_menu(&line, None, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Does what `--demo` asks for, once the people are there.
    fn show_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The one of the overview is its own.
        let model = self.model.read(cx);
        if model.people_demo() == Some(PeopleDemo::Overview) {
            return;
        }
        let Some(demo) = self.model.update(cx, |model, _| model.take_people_demo()) else {
            return;
        };
        match demo {
            PeopleDemo::Whitelist => self.show_whitelist(cx),
            PeopleDemo::Banned => self.choose_tab(Tab::Banned, cx),
            PeopleDemo::Ops => self.choose_tab(Tab::Ops, cx),
            PeopleDemo::Deopped => {
                let person = self.people().and_then(|people| {
                    let persons = people.persons.iter();
                    persons.clone().find(|p| p.op.is_some()).cloned()
                });
                if let (Some(server), Some(person)) = (self.server.clone(), person)
                    && let Some(uuid) = person.uuid
                {
                    let who = mcsm_core::people::Account {
                        name: person.name,
                        uuid,
                    };
                    self.model.update(cx, |model, cx| {
                        model.change_player(&server, crate::app::Act::Deop(who), cx);
                    });
                }
            }
            PeopleDemo::Menu => {
                let Some(key) = self.shown(cx).get(2).map(Shown::key) else {
                    return;
                };
                // Once the lines are drawn and the window has its size, so that
                // the menu has its place.
                cx.spawn_in(window, async move |page, cx| {
                    cx.background_executor().timer(motion::TOAST / 4).await;
                    let _ = page.update_in(cx, |page, window, cx| {
                        page.open_menu(&key, None, window, cx);
                    });
                })
                .detach();
            }
            PeopleDemo::Overview => {}
            PeopleDemo::Add
            | PeopleDemo::AddWrong
            | PeopleDemo::AddBan
            | PeopleDemo::Ban
            | PeopleDemo::OpQuestion
            | PeopleDemo::WhitelistQuestion => self.show_demo_window(demo, window, cx),
        }
    }

    // What is drawn

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let items: Vec<TabItem> = Tab::EACH
            .into_iter()
            .map(|tab| {
                let mut item = TabItem::new(tab.name());
                item.count = self
                    .people()
                    .filter(|_| !self.is_unknown(tab))
                    .map(|_| self.of(tab).count() as u32);
                item
            })
            .collect();
        let selected = Tab::EACH.iter().position(|tab| *tab == self.tab());
        let page = cx.entity().downgrade();
        let row = tabs("user-tabs", &items, selected.unwrap_or_default())
            .name("유저 목록 종류")
            .track_focus(&self.tab_focus)
            .on_select(move |ix, _, cx| {
                if let Some(tab) = Tab::EACH.get(ix).copied() {
                    let _ = page.update(cx, |page, cx| page.choose_tab(tab, cx));
                }
            });
        let search = self.has_search().then(|| {
            div()
                .w_full()
                .max_w(size::USERS_SEARCH)
                .child(text_input(&self.search, "이름 찾기", Surface::Main).icon(IconName::Search))
        });
        let add = self.add_button(cx);
        // The tabs keep their width, and the search gives way to them.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTENT_GAP)
            .min_h(size::CONTROL)
            .mb(size::CONTENT_TABS_BELOW)
            .child(div().flex_none().child(row))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .children(search),
            )
            .child(div().flex_none().child(add))
    }

    /// What stands between the tabs and the lines: the switch of the whitelist
    /// in its tab, and the files of the tab that cannot be read.
    fn head(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // Only the tab of all has them; the number on the menu tells of them.
        let asked = (self.tab() == Tab::All)
            .then(|| self.asked_card(cx))
            .flatten();
        let switch = (self.tab() == Tab::Allowed)
            .then(|| self.whitelist_card(cx))
            .flatten();
        let lists = self.lists_of(self.tab()).iter();
        let unread = lists.filter(|list| self.is_unread(**list)).map(|list| {
            let page = cx.entity().downgrade();
            let again = button(
                ("user-unread-again", *list as usize),
                "다시 확인",
                BtnStyle::Secondary,
            )
            .name(format!("{} 다시 확인", list.file()))
            .compact()
            .on_click(move |_, window, cx| {
                let _ = page.update(cx, |page, cx| page.load(window, cx));
            });
            card()
                .flex()
                .flex_none()
                .items_center()
                .gap(size::CONTENT_GAP)
                .px(size::CONTENT_CARD_PAD_LEFT)
                .py(size::CONTENT_CARD_PAD)
                .mb(size::CARD_GAP)
                .child(div().flex_1().min_w_0().text(style::HEADING).child(line(
                    ("user-unread", *list as usize),
                    text::unreadable(*list),
                )))
                .child(again)
                .into_any_element()
        });
        let cards = asked.into_iter().chain(switch);
        cards.chain(unread).collect()
    }

    fn list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.read {
            None => return div().into_any_element(),
            Some(Err(notice)) => return self.cannot_read(notice.clone(), cx),
            Some(Ok(_)) => {}
        }
        let lines = self.shown(cx);
        let count = lines.len();
        if count == 0 {
            // Nothing is known of a list that cannot be read.
            if self.is_unknown(self.tab()) {
                return div().into_any_element();
            }
            let searched = self.has_search().then(|| clearing(&self.search, cx));
            return match searched.flatten() {
                Some(clear) => nothing_found("user-none", "찾는 이름이 없습니다", Some(clear))
                    .into_any_element(),
                // Somebody stands above, on the card of those who came.
                None if self.tab() == Tab::All && !self.model.read(cx).asked().is_empty() => {
                    div().into_any_element()
                }
                None => nothing_yet("user-none", "아무도 없습니다", []).into_any_element(),
            };
        }
        // The list shows the focus where no line can.
        let marked = !self.cursor_seen(&lines);
        let rows = uniform_list(
            "user-rows",
            count,
            cx.processor(|page, range: std::ops::Range<usize>, window, cx| {
                let lines = page.shown(cx);
                let cursor = page.cursor_at(&lines);
                range
                    .filter_map(|ix| {
                        let line = lines.get(ix)?;
                        page.row(line, ix, lines.len(), cursor == ix, window, cx)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll);
        let list = div()
            .id("user-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label(SharedString::new_static("유저 목록"))
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .on_key_down(cx.listener(Self::on_list_key))
            .child(rows);
        // As high as its lines, and no higher than there is room for.
        let height = size::USER_ROW * count as f32 + size::FILE_LIST_PAD * 2.;
        let area = card()
            .id("user-card")
            .test_support()
            .relative()
            .size_full()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            .pr(size::BAR_ROOM)
            .child(list)
            .when(marked, |this| {
                let mark = focus_mark(&self.focus, radius::CARD, window);
                this.children(mark.map(|mark| mark.id("list-mark").test_support()))
            });
        with_scrollbar(area, "user-bar", &self.scroll, size::FILE_LIST_PAD)
            .h(height)
            .flex_shrink(1.0)
            .into_any_element()
    }

    /// Whether the line the keyboard stands at is one of those on the screen.
    fn cursor_seen(&self, lines: &[Shown<'_>]) -> bool {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let height = handle.bounds().size.height;
        let top = size::USER_ROW * self.cursor_at(lines) as f32 + handle.offset().y;
        // Before the first frame nothing is scrolled.
        height <= px(0.) || (top + size::USER_ROW > px(0.) && top < height)
    }

    fn cannot_read(&self, notice: Notice, cx: &mut Context<Self>) -> AnyElement {
        let page = cx.entity().downgrade();
        card()
            .flex()
            .flex_col()
            .gap(size::CONTENT_GAP)
            .p(size::CONTENT_CARD_PAD_LEFT)
            .items_start()
            .child(line("user-unreadable", notice.what))
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("user-unreadable-fix", notice.fix)),
            )
            .child(
                button("user-again", "다시 확인", BtnStyle::Secondary).on_click(
                    move |_, window, cx| {
                        let _ = page.update(cx, |page, cx| page.load(window, cx));
                    },
                ),
            )
            .into_any_element()
    }
}

/// Takes over what was read of the people of a server. `false` if it is what
/// was there before, which is no reason to draw the page anew.
fn take(read: &mut Option<Result<People, Notice>>, now: Result<People, Notice>) -> bool {
    if read.as_ref() == Some(&now) {
        return false;
    }
    *read = Some(now);
    true
}

impl Render for PeoplePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_none() {
            return div().into_any_element();
        }
        let (server, tab) = (self.server.clone(), self.tab().name());
        let arrived = arriving_in("user-tab", server, tab, window, cx);
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.tab_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .risen(arrived, size::ARRIVE)
                    .children(self.head(cx))
                    .child(self.list(window, cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str) -> Person {
        Person {
            name: name.to_string(),
            uuid: None,
            trusted: false,
            online: false,
            last: None,
            op: None,
            allowed: false,
            ban: None,
        }
    }

    fn people(names: &[&str]) -> People {
        People {
            persons: names.iter().map(|name| person(name)).collect(),
            banned_ips: Vec::new(),
            whitelist_on: Some(false),
            online_mode: true,
            unread: Vec::new(),
        }
    }

    /// The page is read every few seconds, and told only of what is different.
    #[test]
    fn a_reading_that_finds_what_was_there_is_no_news() {
        let mut read = None;
        assert!(take(&mut read, Ok(people(&["Alice"]))), "the first one");
        let told = (0..12)
            .filter(|_| take(&mut read, Ok(people(&["Alice"]))))
            .count();
        assert_eq!(told, 0, "a minute of readings that find the same");
        assert!(take(&mut read, Ok(people(&["Alice", "Bob"]))));
        assert_eq!(read, Some(Ok(people(&["Alice", "Bob"]))));

        let notice = Notice {
            what: "a".to_string(),
            fix: "b".to_string(),
        };
        assert!(take(&mut read, Err(notice.clone())));
        assert!(!take(&mut read, Err(notice)));
    }
}
