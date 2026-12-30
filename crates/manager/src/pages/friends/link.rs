//! The invite link: copying it, and making a new one, which cuts off everyone
//! who came by the one before. The link goes to the clipboard and nowhere else.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, ClipboardItem, Context, ParentElement as _, Styled as _, Task, Window,
    component::dialog::DialogId, div,
};
use mcsm_ui::{
    BtnStyle, IconName, context_menu, dialog, menu_entry, reveal,
    tokens::{color, size},
};

use super::{FriendsPage, text};
use crate::{backend::Who, shell::line};

impl FriendsPage {
    /// Puts the link on the clipboard, and says how many servers it shows.
    pub(super) fn copy_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.model.read(cx).backend().clone();
        let made = backend.invite_link();
        let shown = backend.shown_to_friends();
        let here = self.choices().is_some_and(|choices| choices.shown);
        let exchanges = self.model.read(cx).link_exchanges();
        cx.spawn_in(window, async move |page, cx| {
            let made = made.await;
            let shown = shown.await;
            let _ = page.update_in(cx, |page, window, cx| {
                // An exchange has begun since: this is the link of before it.
                if page.model.read(cx).link_exchanges() != exchanges {
                    return;
                }
                match made {
                    Ok(link) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(link));
                        page.say(text::copied(here, shown), None, window, cx);
                    }
                    Err(error) => page.failed("복사하지 못했습니다", &error, cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn link_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.below("link") else {
            return;
        };
        let page = cx.entity().downgrade();
        let new = menu_entry(
            "friends-new-link",
            "링크 새로 만들기",
            IconName::RotateCw,
            move |_, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.model.update(cx, |model, cx| model.ask_new_link(cx));
                });
            },
        );
        context_menu("초대 링크 메뉴")
            .entry(new)
            .open(at, window, cx);
    }
}

/// How long a line has to be there to have been read.
const READ: Duration = Duration::from_secs(1);

/// How often it is looked who is on while a question says it.
const LOOK: Duration = Duration::from_millis(250);

/// Who is on, by what is so whenever it is called.
type On = Rc<dyn Fn() -> HashSet<Who>>;

/// How many are cut off by the answer, as a question that is open says it.
pub(crate) struct FriendsOn {
    now: On,
    shown: Rc<Shown>,
    /// Ends with the question, which holds this.
    _watching: Task<()>,
}

struct Shown {
    on: RefCell<HashSet<Who>>,
    /// When each of them came, if that was while it is asked.
    came: RefCell<HashMap<Who, Instant>>,
}

impl FriendsOn {
    /// How many the question says, if any.
    pub(crate) fn cut_off(&self) -> Option<usize> {
        Some(self.shown.on.borrow().len()).filter(|on| *on > 0)
    }

    /// Whether anyone is on whom the question does not count, or only since a moment
    /// ago. An answer to it is none about them.
    pub(crate) fn have_just_come(&self, now: Instant) -> bool {
        let (shown, came) = (self.shown.on.borrow(), self.shown.came.borrow());
        let is_new = |who: &Who| {
            let came = came.get(who);
            came.is_some_and(|came| now.saturating_duration_since(*came) < READ)
        };
        let mut on = (self.now)().into_iter();
        on.any(|who| is_new(&who) || !shown.contains(&who))
    }
}

/// Follows who comes and goes while a question is open.
pub(crate) fn follow_friends(now: On, window: &mut Window, cx: &mut App) -> Rc<FriendsOn> {
    let shown = Rc::new(Shown {
        on: RefCell::new(now()),
        came: RefCell::default(),
    });
    let (watched, looks) = (Rc::downgrade(&shown), now.clone());
    let watching = window.spawn(cx, async move |cx| {
        loop {
            cx.background_executor().timer(LOOK).await;
            let Some(shown) = watched.upgrade() else {
                break;
            };
            let on = looks();
            let before = shown.on.replace(on.clone());
            if before == on {
                continue;
            }
            let refreshed = cx.update(|window, cx| {
                let now = cx.background_executor().now();
                let new = on.difference(&before).map(|who| (who.clone(), now));
                shown.came.borrow_mut().extend(new);
                window.refresh();
            });
            if refreshed.is_err() {
                break;
            }
        }
    });
    Rc::new(FriendsOn {
        now,
        shown,
        _watching: watching,
    })
}

/// Asks, with how many are on: whom a new link cuts off. The number follows who
/// comes and goes while it is asked.
pub(crate) fn new_link_dialog(
    friends: On,
    answer: impl Fn(bool, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> DialogId {
    let friends = follow_friends(friends, window, cx);
    let refused = answer.clone();
    dialog("초대 링크를 새로 만들까요?")
        .body(move |_, _| {
            let cut = friends.cut_off();
            let cut = cut.map(|on| format!("친구 {on}명의 접속이 끊깁니다."));
            div()
                .flex()
                .flex_col()
                .gap(size::DIALOG_GAP)
                .text_color(color::DIM)
                .child(line(
                    "new-link-old",
                    "전에 준 링크로는 더 들어올 수 없습니다.",
                ))
                .child(
                    reveal("new-link-cut-row", cut, |cut, _, _| {
                        line("new-link-cut", cut)
                    })
                    .gap(size::DIALOG_GAP),
                )
        })
        .cancel_first()
        .on_cancel(move |_, cx| refused(false, cx))
        .action("새로 만들기", BtnStyle::Primary, move |_, cx| {
            answer(true, cx);
            true
        })
        .open(window, cx)
}
