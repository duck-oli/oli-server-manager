//! What the launcher shows and does as an app: which page is in front, what the friend
//! asks of [`Desk`], and whether it stays without a window. The window is
//! [`crate::shell::Shell`].

use std::{collections::HashMap, rc::Rc, sync::Arc, time::Instant};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Task, Window, size,
};
use mcsm_core::{
    layout::{Layout, LayoutChange},
    run::split_args,
};
use mcsm_link::{Invite, Place};
use mcsm_ui::{
    RowState, toast,
    tokens::{motion, size as sizes},
    window_options,
};

use crate::{
    Error,
    desk::Desk,
    line::{Big, NOT_KEPT, line},
    one::Taken,
    pages::own::{as_typed, busy},
    paths::APP_NAME,
    shell::{BEHIND, Shell, holds_back},
    shown::{Consent, Goto, Id, Login, Shown, Step},
    tray::TrayEvent,
};

const TOO_MANY: &str = "서버를 더 추가할 수 없습니다. 안 쓰는 서버를 삭제하세요";
const STAYS: &str = "게임하는 동안 런처가 시계 옆에 남습니다";
const STAYS_TO_FETCH: &str = "받는 동안 런처가 시계 옆에 남습니다";

/// What the launcher asks of the notification area.
pub trait Desktop {
    /// Puts an icon there, to come back by. `false` if there can be none.
    fn stay(&self) -> bool;
    fn leave(&self);
    /// A notice beside the icon.
    fn notify(&self, text: &str);
    /// Makes the window small in place of closing it, where there can be no icon. `false`
    /// if it is to be closed all the same.
    fn make_small(&self, window: &Window) -> bool {
        window.minimize_window();
        true
    }
}

/// What `--demo` opens of a server once that is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShowsMenu {
    /// The menu at its tile in the rail.
    Rail,
    /// The menu at its line on home.
    Home,
    /// The question whether it goes, and whether the box in it is ticked.
    Delete { bin: bool },
}

/// Without the notification area.
pub struct NoDesktop {
    /// The launcher has something to go on with. That of `--demo` has not, and ends.
    pub goes_on: bool,
}

impl Desktop for NoDesktop {
    fn stay(&self) -> bool {
        false
    }

    fn leave(&self) {}

    fn notify(&self, _: &str) {}

    fn make_small(&self, window: &Window) -> bool {
        if self.goes_on {
            window.minimize_window();
        }
        self.goes_on
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Home,
    Server(Id),
    Settings,
}

/// The tabs of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Content(Place),
    Settings,
}

impl Tab {
    pub(crate) const ALL: [Tab; 4] = [
        Tab::Content(Place::Mod),
        Tab::Content(Place::ResourcePack),
        Tab::Content(Place::Shader),
        Tab::Settings,
    ];
}

/// How the finding is shown from the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Find {
    Modrinth,
    CurseForge,
    /// And the folder of downloads is watched.
    Watching,
}

/// Shows something of the rail, as a drag. `false` while it is not drawn yet.
pub(crate) type ShowsOrder = Box<dyn Fn(&mut RowState) -> bool>;

/// JVM options as they stand in their field. They are kept once the friend is done with
/// them and they can be used. Until then what worked before stays, and so do they.
#[derive(Debug, Clone)]
struct Draft {
    text: String,
    /// What the field was filled with as recommended.
    filled_with: String,
}

pub struct Launcher {
    desk: Arc<dyn Desk>,
    desktop: Rc<dyn Desktop>,
    /// As the desk showed it last.
    shown: Shown,
    /// The servers and folders as the rail has them.
    layout: Layout,
    page: Page,
    tab: Tab,
    /// The tab each server was left with.
    tabs: HashMap<Id, Tab>,
    /// JVM options that are typed and not kept yet.
    drafts: HashMap<Id, Draft>,
    window: Option<AnyWindowHandle>,
    /// The window was closed, or made small, and no page is seen.
    unseen: bool,
    /// The server whose page the desk was told is seen.
    seen: Option<Id>,
    /// The window is being made.
    opens: bool,
    /// Something went to the page in front while there was no window: a link, a notice or
    /// what ended.
    led: bool,
    /// The friend went to another page since a link was put in last: what comes of
    /// that link does not take them from there.
    went: bool,
    /// The last notice that was followed, and the last that was shown.
    followed: u64,
    told: u64,
    /// What the big button of the page is and agrees to, and since when.
    big: Option<(Big, Option<Consent>)>,
    since: Instant,
    /// The window is to ask whether the launcher may end.
    asks_to_quit: bool,
    /// The last time the friend was asked anew about a folder.
    asked_anew: u64,
    /// The servers of which they are still to be asked anew.
    folder_questions: Vec<Id>,
    /// A link from outside that the window is to ask about: the last one only.
    link: Option<Invite>,
    /// It waits behind another question, or did.
    waited: bool,
    /// The second starts that wait until it is in the window.
    handed: Vec<Taken>,
    /// The links from outside of which it is being looked up whether their manager is there,
    /// by their number, each with the second start that waits.
    looking: Vec<(u64, Option<Taken>)>,
    /// The number of the last that came, and that of the last that is asked about.
    came: u64,
    asked: u64,
    /// The window is to begin to look for something, as `--demo` shows it.
    asks_to_find: Option<Find>,
    /// What `--demo` shows of the menu of a server, and of which.
    pub(crate) shows_menu: Option<(Id, ShowsMenu)>,
    /// What `--demo` shows of the rail.
    shows_order: Option<ShowsOrder>,
    quits: bool,
    /// Whether a new version waits, by who fetches it: what is shown of it can lag.
    update_waits: Box<dyn Fn() -> bool>,
    /// The server of what ended without a window and has something to tell, until there
    /// is a window.
    unsaid: Option<Id>,
    _watching: Task<()>,
}

impl Launcher {
    pub fn new(desk: Arc<dyn Desk>, desktop: Rc<dyn Desktop>, cx: &mut Context<Self>) -> Launcher {
        let mut watch = desk.shown();
        let shown = watch.borrow_and_update().clone();
        let watching = cx.spawn(async move |this, cx| {
            while watch.changed().await.is_ok() {
                // Copied and let go: it is written to from other threads.
                let now = watch.borrow_and_update().clone();
                if this.update(cx, |this, cx| this.follow(now, cx)).is_err() {
                    break;
                }
            }
        });
        let layout = shown.layout();
        Launcher {
            desk,
            desktop,
            shown,
            layout,
            page: Page::Home,
            tab: Tab::ALL[0],
            tabs: HashMap::new(),
            drafts: HashMap::new(),
            window: None,
            unseen: false,
            seen: None,
            opens: false,
            led: false,
            went: false,
            followed: 0,
            told: 0,
            big: None,
            since: cx.background_executor().now(),
            asks_to_quit: false,
            asked_anew: 0,
            folder_questions: Vec::new(),
            link: None,
            waited: false,
            handed: Vec::new(),
            looking: Vec::new(),
            came: 0,
            asked: 0,
            asks_to_find: None,
            shows_menu: None,
            shows_order: None,
            quits: false,
            update_waits: Box::new(|| false),
            unsaid: None,
            _watching: watching,
        }
    }

    pub fn window(&self) -> Option<AnyWindowHandle> {
        self.window
    }

    pub fn page(&self) -> &Page {
        &self.page
    }

    /// Notes what of the page an update waits for: whether a window lies over it, and
    /// whether something typed on it is not kept yet.
    pub(crate) fn cover(&mut self, covered: bool, cx: &mut Context<Self>) {
        let now = (covered, self.types());
        let before = (self.shown.covered, self.shown.typed);
        (self.shown.covered, self.shown.typed) = now;
        if before != now {
            cx.notify();
        }
    }

    /// Whether the launcher is at its end.
    pub fn quits(&self) -> bool {
        self.quits
    }

    pub(crate) fn desk(&self) -> &Arc<dyn Desk> {
        &self.desk
    }

    pub(crate) fn shown(&self) -> &Shown {
        &self.shown
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Changes the order of the servers, at once on the screen.
    pub fn change_layout(&mut self, change: LayoutChange, cx: &mut Context<Self>) {
        self.desk.change_order(change);
        // As it stands with that: what the desk shows comes only after this.
        self.shown.order = self.desk.shown().borrow().order.clone();
        self.layout = self.shown.layout();
        cx.notify();
    }

    pub(crate) fn tab(&self) -> Tab {
        self.tab
    }

    /// Takes in how it stands now.
    fn follow(&mut self, now: Shown, cx: &mut Context<Self>) {
        // A server can be hidden for a moment: what was typed on its page is kept while
        // it is still shown.
        if let Page::Server(id) = &self.page
            && now.find(id).is_none()
        {
            self.keep_draft();
        }
        let before = std::mem::replace(&mut self.shown, now);
        (self.shown.covered, self.shown.typed) = (before.covered, before.typed);
        self.layout = self.shown.layout();
        let notices = self.shown.notices.clone();
        let followed = self.followed;
        for notice in notices.iter().filter(|one| one.number > followed) {
            match &notice.open {
                _ if self.went => {}
                Some(Goto::Home) => self.open(Page::Home, cx),
                Some(Goto::Server(id)) => self.open(Page::Server(id.clone()), cx),
                None => {}
            }
            if notice.front {
                self.show(cx);
            }
        }
        if let Some(last) = notices.last() {
            self.followed = last.number;
        }
        if let Page::Server(id) = &self.page
            && self.shown.find(id).is_none()
        {
            self.open(Page::Home, cx);
        }
        self.mark_big(cx);
        if self.window.is_none() {
            self.go_on_hidden(&before, cx);
        }
        cx.notify();
    }

    /// Without a window: tells once that the launcher stays, and ends it with the game,
    /// unless there is something to tell the friend.
    fn go_on_hidden(&mut self, before: &Shown, cx: &mut Context<Self>) {
        // What ends is looked at as it does, and what it has to say is kept until it can
        // be told: something else may still go on, or be written.
        let playing = self.shown.playing.as_ref();
        let game = before.playing.as_ref().and_then(|one| one.id.clone());
        let game = game.filter(|_| playing.is_none());
        let doing = self.shown.doing.as_ref().map(|one| &one.id);
        let played = playing.and_then(|one| one.id.as_ref());
        let work = before.doing.as_ref().map(|one| one.id.clone());
        // One whose game is there now is not over.
        let work = work.filter(|id| doing != Some(id) && played != Some(id));
        let ended = work.into_iter().chain(game);
        if let Some(id) = ended.into_iter().find(|id| self.has_to_say(id)) {
            self.unsaid = Some(id);
        }
        if goes_on(&self.shown) {
            return self.tell_that_it_stays();
        }
        let Some(id) = self.unsaid.take() else {
            // A fetched update would be lost with this launcher, which ends for it in a
            // moment: see `updates::attend`.
            if self.has_link() && !self.quits {
                self.show(cx);
            } else if goes_on(before) && !(self.update_waits)() {
                self.quit(cx);
            }
            return;
        };
        // Whatever page was left in front.
        if self.shown.find(&id).is_some() {
            self.open(Page::Server(id), cx);
        }
        self.show(cx);
    }

    /// Whether there is something to tell of what ended for a server.
    fn has_to_say(&self, id: &Id) -> bool {
        let failed = self.shown.of.get(id).is_some_and(|of| of.failed.is_some());
        // As it will be once nothing else goes on: what another server does says
        // nothing of this one.
        let alone = Shown {
            playing: None,
            doing: None,
            ..self.shown.clone()
        };
        let line = line(&alone, id);
        failed
            || self.shown.login != Login::In
            || !line.acts.is_empty()
            || matches!(line.big, Big::Get { .. })
    }

    /// Who is asked whether a new version is fetched and waits, see `updates::attend`.
    pub fn ask_for_updates(&mut self, waits: impl Fn() -> bool + 'static) {
        self.update_waits = Box::new(waits);
    }

    fn tell_that_it_stays(&mut self) {
        let step = self.shown.doing.as_ref().map(|doing| doing.step);
        let why = match (&self.shown.playing, step) {
            (Some(_), _) => STAYS,
            (None, Some(Step::Fetching(_))) => STAYS_TO_FETCH,
            _ => return,
        };
        if !self.shown.told_tray {
            self.desktop.notify(why);
            // Before the desk says so.
            self.shown.told_tray = true;
            self.desk.told_tray();
        }
    }

    /// Opens a page as the friend asks for it.
    pub(crate) fn go_to(&mut self, page: Page, cx: &mut Context<Self>) {
        self.went |= self.page != page;
        self.open(page, cx);
    }

    pub fn open(&mut self, page: Page, cx: &mut Context<Self>) {
        self.led = self.window.is_none();
        if self.page != page {
            self.keep_draft();
            if let Page::Server(id) = &page {
                let left = self.tabs.get(id).copied();
                self.tab = left.unwrap_or_else(|| self.first_tab(id));
            }
            self.page = page;
            self.big = None;
            self.see();
        }
        self.mark_big(cx);
        cx.notify();
    }

    /// Tells the desk which page is seen, where that is another by now.
    fn see(&mut self) {
        let seen = match &self.page {
            Page::Server(id) if !self.unseen => Some(id.clone()),
            _ => None,
        };
        if self.seen == seen {
            return;
        }
        self.seen = seen;
        match &self.seen {
            Some(id) => self.desk.look(id),
            None => self.desk.leave(false),
        }
    }

    /// Nothing of the window is seen from here on. It is gone if `closed`.
    fn lose_sight(&mut self, closed: bool) {
        self.unseen = true;
        self.seen = None;
        self.desk.leave(closed);
    }

    /// The window is there to be seen again.
    pub(crate) fn seen_again(&mut self) {
        if std::mem::take(&mut self.unseen) {
            self.see();
        }
    }

    /// The tab that was in front, or another where that has nothing of the server.
    fn first_tab(&self, id: &Id) -> Tab {
        let of = self.shown.of.get(id);
        let has = |tab: Tab| match tab {
            Tab::Content(place) => of.is_some_and(|of| {
                let mut files = of.pack.iter().flat_map(|pack| &pack.files);
                files.any(|file| file.place == place) || of.mine.of(place).next().is_some()
            }),
            Tab::Settings => false,
        };
        let mut all = [self.tab].into_iter().chain(Tab::ALL);
        all.find(|tab| has(*tab)).unwrap_or(Tab::ALL[0])
    }

    pub fn choose(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.keep_draft();
        self.tab = tab;
        if let Page::Server(id) = &self.page {
            self.tabs.insert(id.clone(), tab);
        }
        cx.notify();
    }

    /// The JVM options of a server that are typed and not kept.
    pub(crate) fn draft(&self, id: &Id) -> Option<&str> {
        self.drafts.get(id).map(|draft| draft.text.as_str())
    }

    /// Notes what stands in the field, which was filled with `filled_with` as recommended.
    pub(crate) fn type_jvm(&mut self, id: &Id, text: &str, filled_with: String) {
        let own = self.shown.of.get(id).and_then(|of| of.own.jvm.as_ref());
        if text.trim() == own.unwrap_or(&filled_with).trim() {
            // Nothing is changed.
            self.drafts.remove(id);
            return;
        }
        let text = text.to_string();
        self.drafts.insert(id.clone(), Draft { text, filled_with });
    }

    /// Whether something that can be used is typed on the page in front and not kept yet.
    pub(crate) fn types(&self) -> bool {
        let Page::Server(id) = &self.page else {
            return false;
        };
        self.draft(id).is_some_and(|text| split_args(text).is_ok())
    }

    /// Keeps what was typed on the page in front, if it can be used.
    pub(crate) fn keep_draft(&mut self) {
        let Page::Server(id) = &self.page else {
            return;
        };
        let can_be_used = |draft: &mut Draft| split_args(&draft.text).is_ok();
        let Some(draft) = self
            .drafts
            .get_mut(id)
            .is_some_and(can_be_used)
            .then(|| self.drafts.remove(id))
            .flatten()
        else {
            return;
        };
        let typed = draft.text.trim().to_string();
        let Some(of) = self.shown.of.get_mut(id) else {
            return;
        };
        let recommended = of.pack.as_ref().map(|pack| as_typed(&pack.jvm));
        let is_recommended = typed == draft.filled_with || recommended.as_ref() == Some(&typed);
        let own = (!is_recommended).then_some(typed);
        if of.own.jvm != own {
            // The field can be made anew before the desk tells.
            of.own.jvm.clone_from(&own);
            self.desk.set_jvm(id, own);
        }
    }

    /// Notes since when the big button of the page is what it is.
    fn mark_big(&mut self, cx: &mut Context<Self>) {
        let big = match &self.page {
            Page::Server(id) => Some(self.offer(id)),
            _ => None,
        };
        if self.big != big {
            self.big = big;
            self.since = cx.background_executor().now();
        }
    }

    /// The big button of a server, and what [받고 플레이] would agree to.
    pub(crate) fn offer(&self, id: &Id) -> (Big, Option<Consent>) {
        let big = line(&self.shown, id).big;
        let consents = matches!(big, Big::Get { .. });
        (big, consents.then(|| self.shown.consent(id)).flatten())
    }

    /// The big button of the page was pressed while it was `big` and agreed to `agreed`. The second of a double
    /// click, which is said by `again`, never counts. [받고 플레이] is a yes to what is
    /// fetched: a press of it counts only if it `began` once the button could be read.
    pub(crate) fn press(
        &mut self,
        (big, agreed): (Big, Option<Consent>),
        began: Instant,
        again: bool,
    ) {
        let Page::Server(id) = &self.page else {
            return;
        };
        let consents = matches!(big, Big::Get { .. });
        if again || (consents && began < self.since + motion::ARM) {
            return;
        }
        let id = id.clone();
        // It is played with what stands there.
        self.keep_draft();
        self.desk.press(&id, big, agreed.as_ref());
    }

    /// The big button of a server from its menu, while it is `big`. Nothing that is fetched
    /// is ever agreed to there: its page is opened, where size and sender stand beside the
    /// button.
    pub(crate) fn press_of(&mut self, id: &Id, big: Big, cx: &mut Context<Self>) {
        let page = Page::Server(id.clone());
        if self.page != page {
            self.go_to(page, cx);
        }
        if !matches!(big, Big::Get { .. } | Big::Sizing { .. }) {
            // It is played with what stands there.
            self.keep_draft();
            self.desk.press(id, big, None);
        }
    }

    /// Opens a server and plays on it, from home.
    pub(crate) fn play_at(&mut self, id: Id, cx: &mut Context<Self>) {
        self.go_to(Page::Server(id.clone()), cx);
        self.desk.press(&id, Big::Play, None);
    }

    /// Adds the manager of a link, which the friend has agreed to.
    pub fn add(&mut self, invite: Invite, cx: &mut Context<Self>) {
        self.went = false;
        let desk = self.desk.clone();
        cx.spawn(async move |this, cx| {
            if let Err(error) = desk.add(invite).await {
                let _ = this.update(cx, |this, cx| this.not_added(&error, cx));
            }
        })
        .detach();
    }

    /// Takes a link from outside, which `taken` answers where a second start handed it
    /// over. The friend is asked about a manager that is not there yet, and nothing is
    /// done with the link before: any web page can send one. That of a manager they have
    /// is added at once.
    pub fn take(&mut self, invite: Invite, taken: Option<Taken>, cx: &mut Context<Self>) {
        // Nobody could agree to it here any more: the second start then tries again.
        if self.quits {
            return;
        }
        self.came += 1;
        self.looking.push((self.came, taken));
        if self.holds_back(cx) {
            self.look_up_later(invite, self.came, cx);
        } else {
            self.look_up(invite, self.came, cx);
        }
    }

    /// What comes of a link can go to another page and tells something: not under an open
    /// menu, and not over a notice by which something is taken back.
    fn holds_back(&self, cx: &mut App) -> bool {
        self.window.is_some_and(|window| {
            let held = window.update(cx, |_, window, cx| holds_back(window, cx));
            held.unwrap_or(false)
        })
    }

    fn look_up_later(&mut self, invite: Invite, number: u64, cx: &mut Context<Self>) {
        // There is a window that will tell what comes of it: the second start is not kept.
        let looking = self.looking.iter_mut().find(|(of, _)| *of == number);
        let taken = looking.and_then(|(_, taken)| taken.take());
        taken.into_iter().for_each(Taken::answer);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BEHIND).await;
                let held = this.update(cx, |this, cx| this.holds_back(cx));
                match held {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => return,
                }
            }
            let _ = this.update(cx, |this, cx| {
                if !this.quits {
                    this.look_up(invite, number, cx);
                }
            });
        })
        .detach();
    }

    /// Adds the manager of a link from outside, the `number`th that came, if it is there,
    /// and has the friend asked about it if not. It stands in `looking` until then.
    fn look_up(&mut self, invite: Invite, number: u64, cx: &mut Context<Self>) {
        let of_it = {
            let shown = self.desk.shown();
            let shown = shown.borrow();
            let is_there = shown.managers.iter().any(|one| one.host == invite.host);
            let ids = shown.servers().map(|(id, ..)| id);
            is_there.then(|| ids.filter(|id| id.host == invite.host).collect::<Vec<_>>())
        };
        if of_it.is_some() {
            self.went = false;
        }
        match of_it.as_deref().unwrap_or_default() {
            // It leads to them once they are there.
            [] => {}
            // The page stays under a question that is about it.
            _ if mcsm_ui::dialog_is_open(cx) => {}
            [one] => self.open(Page::Server(one.clone()), cx),
            _ => self.open(Page::Home, cx),
        }
        let desk = self.desk.clone();
        cx.spawn(async move |this, cx| {
            // What is on the screen can be behind the list.
            let added = desk.add_known(invite.clone()).await;
            let _ = this.update(cx, |this, cx| {
                let looked = this.looking.iter().position(|(of, _)| *of == number);
                let looked = looked.map(|at| this.looking.swap_remove(at).1);
                // The window failed meanwhile, and none is tried again.
                let is_lost = looked.is_none() && this.window.is_none() && !this.opens;
                let taken = looked.flatten();
                match added {
                    Ok(true) => taken.into_iter().for_each(Taken::answer),
                    Ok(false) if is_lost => {}
                    Ok(false) => this.ask_about(invite, number, taken, cx),
                    // One that came while closing is not answered: the second start then
                    // tries again.
                    Err(Error::Closed) => {}
                    Err(error) => {
                        // The user reads why in this window.
                        taken.into_iter().for_each(Taken::refuse);
                        this.not_added(&error, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// The window is to ask about a link from outside, the `number`th that came.
    fn ask_about(
        &mut self,
        invite: Invite,
        number: u64,
        taken: Option<Taken>,
        cx: &mut Context<Self>,
    ) {
        if self.quits {
            return;
        }
        // A later one can have been looked up sooner.
        if number >= self.asked {
            self.asked = number;
            self.link = Some(invite);
        }
        self.handed.extend(taken);
        cx.notify();
    }

    /// Whether a link from outside is still to be asked about.
    pub(crate) fn has_link(&self) -> bool {
        self.link.is_some() || !self.looking.is_empty()
    }

    /// The window asks something else now.
    pub(crate) fn link_waits(&mut self) {
        self.waited = true;
    }

    /// Looks the link up anew if it has waited: its manager can be there by now. `false` if
    /// it is to be shown as it is.
    pub(crate) fn look_again(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.waited) {
            return false;
        }
        if let Some(invite) = self.link.take() {
            // A later one that is still being looked up goes before it.
            self.looking.push((self.asked, None));
            self.look_up(invite, self.asked, cx);
        }
        true
    }

    /// There is a window that asks about the last link, or will after another question.
    pub(crate) fn link_is_seen(&mut self) {
        self.handed.drain(..).for_each(Taken::answer);
    }

    pub(crate) fn link(&self) -> Option<&Invite> {
        self.link.as_ref()
    }

    pub(crate) fn take_link(&mut self) -> Option<Invite> {
        self.link.take()
    }

    /// The window asks something else first. One that came since is asked about instead.
    pub(crate) fn keep_link(&mut self, invite: Invite) {
        self.link.get_or_insert(invite);
    }

    fn not_added(&self, error: &Error, cx: &mut Context<Self>) {
        let said = match error {
            Error::Closed => return,
            Error::TooMany => TOO_MANY,
            _ => NOT_KEPT,
        };
        tracing::warn!("a manager was not added");
        self.say(said, cx);
    }

    /// A notice in the window, if there is one.
    pub(crate) fn say(&self, text: &'static str, cx: &mut Context<Self>) {
        if let Some(window) = self.window {
            let _ = window.update(cx, |_, window, cx| toast(text).show(window, cx));
        }
    }

    /// The notice that was not shown yet. Of more than one the last is.
    /// With the number by which it is taken back.
    pub(crate) fn new_notice(&mut self) -> Option<(String, Option<u64>)> {
        let mut notices = self.shown.notices.iter().rev();
        let last = notices.find(|one| !one.text.is_empty())?;
        (std::mem::replace(&mut self.told, last.number) < last.number)
            .then(|| (last.text.clone(), last.back))
    }

    /// The friend opens the launcher again, by its icon or a second start. One whose window
    /// was closed begins at home as a start does, but for what they were writing, what is
    /// still to be asked and where something has led since.
    pub fn come_back(&mut self, cx: &mut Context<Self>) {
        // What could be used of it was kept with the close.
        let writes = matches!(&self.page, Page::Server(id) if self.draft(id).is_some());
        let asks = self.asks_to_quit || self.has_link() || self.has_folder_question();
        let is_closed = self.window.is_none() && !self.opens;
        if is_closed && !self.led && !writes && !asks {
            self.open(Page::Home, cx);
        }
        self.show(cx);
    }

    /// What was asked of the icon, or has become of it.
    pub fn tray_said(&mut self, event: TrayEvent, cx: &mut Context<Self>) {
        match event {
            TrayEvent::Open => self.come_back(cx),
            // Nobody asked for the window: it is there as it was left.
            TrayEvent::Lost => self.show(cx),
            TrayEvent::Quit => self.quit_requested(cx),
            TrayEvent::SettingsChanged => {}
        }
    }

    /// Brings the window to the front, or opens it, at the page it is on.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        self.desk.window_shown();
        match self.window {
            Some(window) => {
                // Not now: it may be the one that asks.
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                    cx.activate(true);
                });
            }
            None => {
                let launcher = cx.entity();
                cx.defer(move |cx| open_window(&launcher, cx));
            }
        }
    }

    fn goes_on(&self) -> bool {
        goes_on(&self.shown)
    }

    /// The window could not be made. The launcher ends with that only if it has nothing to
    /// stay for, or nothing to come back by.
    pub fn window_failed(&mut self, cx: &mut Context<Self>) {
        self.opens = false;
        // Nobody will see the link here: who handed it over tries again.
        self.link = None;
        self.handed.clear();
        self.looking.clear();
        if !self.goes_on() || !self.desktop.stay() {
            self.quit(cx);
        }
    }

    /// The window is to be closed. While something goes on the launcher stays: without the
    /// window if there is an icon to come back by, and else with a small one.
    pub fn close_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_draft();
        if !self.goes_on() {
            return self.quit_requested(cx);
        }
        if !self.desktop.stay() {
            match self.desktop.make_small(window) {
                true => self.lose_sight(false),
                false => self.quit_requested(cx),
            }
            return;
        }
        self.lose_sight(true);
        self.window = None;
        window.remove_window();
        self.tell_that_it_stays();
    }

    /// The launcher is to end. A game that goes through it to the server would lose that:
    /// this is asked first.
    pub fn quit_requested(&mut self, cx: &mut Context<Self>) {
        self.keep_draft();
        // The work itself, which may be ahead of what is on the screen.
        if self.desk.shown().borrow().carried().is_none() {
            return self.quit(cx);
        }
        self.asks_to_quit = true;
        self.show(cx);
        cx.notify();
    }

    pub(crate) fn take_quit_question(&mut self) -> bool {
        std::mem::take(&mut self.asks_to_quit)
    }

    /// Notes the servers whose folder was another than the friend was asked about, each
    /// once. `false` if there is none.
    pub(crate) fn has_folder_question(&mut self) -> bool {
        for (number, id) in &self.shown.asks_anew {
            if *number > self.asked_anew && !self.folder_questions.contains(id) {
                self.folder_questions.push(id.clone());
            }
        }
        let numbers = self.shown.asks_anew.iter().map(|(number, _)| *number);
        self.asked_anew = numbers.max().unwrap_or(0).max(self.asked_anew);
        let shown = &self.shown;
        self.folder_questions.retain(|id| shown.find(id).is_some());
        !self.folder_questions.is_empty()
    }

    /// The first of them that can be deleted now.
    pub(crate) fn take_folder_question(&mut self) -> Option<Id> {
        let shown = &self.shown;
        let mut waits = self.folder_questions.iter();
        let free = waits.position(|id| busy(shown, id).is_none())?;
        Some(self.folder_questions.remove(free))
    }

    pub(crate) fn ask_to_find(&mut self, find: Find) {
        self.asks_to_find = Some(find);
    }

    pub(crate) fn show_order(&mut self, shows: Option<ShowsOrder>) {
        self.shows_order = shows;
    }

    pub(crate) fn take_shown_order(&mut self) -> Option<ShowsOrder> {
        self.shows_order.take()
    }

    pub(crate) fn take_find_question(&mut self) -> Option<Find> {
        self.asks_to_find.take()
    }

    pub(crate) fn quit(&mut self, cx: &mut Context<Self>) {
        self.quits = true;
        self.desktop.leave();
        mcsm_ui::quit(cx);
    }
}

/// A game or a download is there that the launcher stays for, or something is still
/// written.
fn goes_on(shown: &Shown) -> bool {
    shown.playing.is_some() || shown.doing.is_some() || shown.writes > 0
}

/// Opens the one window of the launcher.
pub fn open_window(launcher: &Entity<Launcher>, cx: &mut App) {
    let is_new = launcher.update(cx, |launcher, _| {
        launcher.window.is_none() && !std::mem::replace(&mut launcher.opens, true)
    });
    // One that is being made is as good as there.
    if !is_new {
        return;
    }
    let at = size(sizes::WINDOW.0, sizes::WINDOW.1);
    let min = size(sizes::WINDOW_MIN.0, sizes::WINDOW_MIN.1);
    let mut options = window_options(Bounds::centered(None, at, cx), Some(min));
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some(APP_NAME.into());
    }
    let of = launcher.clone();
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        let handle = window.window_handle();
        of.update(cx, |launcher, _| {
            launcher.window = Some(handle);
            launcher.opens = false;
            launcher.led = false;
            // With the window it is there to be seen.
            launcher.unsaid = None;
            launcher.desktop.leave();
            launcher.seen_again();
        });
        let closing = of.clone();
        window.on_window_should_close(cx, move |window, cx| {
            closing.update(cx, |launcher, cx| launcher.close_requested(window, cx));
            // What closing means is done.
            false
        });
        cx.new(|cx| Shell::new(of.clone(), window, cx))
    });
    let launcher = launcher.clone();
    cx.spawn(async move |cx| {
        if opening.await.is_err() {
            tracing::error!("the window cannot be opened");
            cx.update(|cx| launcher.update(cx, |launcher, cx| launcher.window_failed(cx)));
        }
    })
    .detach();
    cx.activate(true);
}
