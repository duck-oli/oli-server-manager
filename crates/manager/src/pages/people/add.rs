//! What adds to the lists and gives rights: the button beside the tabs, the
//! window it opens for a name, and the question before OP is given, to someone
//! of a line or to a name that was typed. A name that is typed is always looked
//! up: the account has the number, and also its own way of writing the name.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    SharedString, Styled as _, Window, div,
};
use mcsm_core::people::{Account, is_player_name, lists::List};
use mcsm_ui::{
    BtnStyle, IconName, InputState, button, checkbox, dialog,
    tokens::{color, motion, size},
};

use super::{
    PeoplePage, Tab, ban, text,
    window::{self, Asked, Question, named_field},
};
use crate::{
    app::{Act, AppModel, Held, PeopleDemo},
    shell::line,
};

const NAME: &str = "마인크래프트 이름";
const WRONG_NAME: &str = "영문자, 숫자, _ 16자까지 적으세요";
const ADD: &str = "추가";
const GIVE: &str = "OP 주기";

/// The window for a name.
struct Add {
    name: Entity<InputState>,
    /// Among everyone, where the user chooses what the name is added to.
    choose: bool,
    allow: bool,
    op: bool,
    unread: Vec<List>,
}

impl Add {
    fn ready(&self, cx: &App) -> bool {
        is_player_name(&window::typed(&self.name, cx)) && (self.allow || self.op)
    }
}

/// One of the two that can be chosen, or that its list cannot be read.
fn choice(
    id: &'static str,
    label: &'static str,
    on: bool,
    unreadable: Option<List>,
    set: fn(&mut Add, bool),
    searching: bool,
    cx: &mut Context<Asked<Add>>,
) -> AnyElement {
    if let Some(list) = unreadable {
        return div()
            .text_color(color::DIM)
            .child(line(id, text::unreadable(list)))
            .into_any_element();
    }
    let asked = cx.entity().downgrade();
    checkbox(id, label, on)
        // What was chosen went with the name that is looked up.
        .disabled(searching)
        .on_change(move |on, _, cx| {
            let _ = asked.update(cx, |asked, cx| {
                set(&mut asked.what, on);
                cx.notify();
            });
        })
        .into_any_element()
}

impl Question for Add {
    fn draw(asked: &mut Asked<Add>, _: &mut Window, cx: &mut Context<Asked<Add>>) -> AnyElement {
        let typed = window::typed(&asked.what.name, cx);
        let wrong = asked.unfound.clone().or_else(|| {
            let wrong = !typed.is_empty() && !is_player_name(&typed);
            wrong.then(|| SharedString::from(WRONG_NAME))
        });
        let what = &asked.what;
        let searching = asked.searching();
        let field = named_field(NAME, &what.name, wrong, searching);
        let (allow, op) = (what.allow, what.op);
        let unreadable = |list| what.unread.contains(&list).then_some(list);
        let (no_allow, no_op) = (unreadable(List::Whitelist), unreadable(List::Ops));
        let choices = what.choose.then(|| {
            div()
                .flex()
                .flex_col()
                .child(choice(
                    "add-allow",
                    "화이트리스트에 넣기",
                    allow,
                    no_allow,
                    |add, on| add.allow = on,
                    searching,
                    cx,
                ))
                .child(choice(
                    "add-op",
                    GIVE,
                    op,
                    no_op,
                    |add, on| add.op = on,
                    searching,
                    cx,
                ))
        });
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(field)
            .children(choices)
            .into_any_element()
    }
}

/// Opens the window that adds a name, as the tab `tab` has it, and gives the
/// field of the name.
fn open_add(
    model: &Entity<AppModel>,
    server: &str,
    tab: Tab,
    unread: &[List],
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let name = cx.new(|cx| InputState::new(window, cx));
    let what = Add {
        name: name.clone(),
        choose: tab == Tab::All,
        allow: match tab {
            Tab::Ops => false,
            _ => !unread.contains(&List::Whitelist),
        },
        op: tab == Tab::Ops,
        unread: unread.to_vec(),
    };
    let title = match tab {
        Tab::Ops => "OP 추가",
        _ => "유저 추가",
    };
    let asked = window::asked(model, server, what, window, cx);
    asked.update(cx, |asked, cx| asked.hear(&name, window, cx));
    let (state, answered) = (asked.clone(), asked.clone());
    let dialog = dialog(title).checked_action(
        move |cx| {
            let asked = state.read(cx);
            asked.answer(ADD, asked.what.ready(cx), cx)
        },
        BtnStyle::Primary,
        move |window, cx| {
            answered.update(cx, |asked, cx| {
                let name = window::typed(&asked.what.name, cx);
                let (allow, op) = (asked.what.allow, asked.what.op);
                if !asked.answer(ADD, asked.what.ready(cx), cx).1 {
                    return;
                }
                if !op {
                    let act = move |who| Act::Add { who, allow, op };
                    asked.look_up(name, None, act, window, cx);
                    return;
                }
                // OP is asked about first, by the account's own name, in the
                // place of this window.
                let then = move |who,
                                 asked: &mut Asked<Add>,
                                 window: &mut Window,
                                 cx: &mut Context<Asked<Add>>| {
                    let (model, server) = (asked.model.clone(), asked.server.clone());
                    asked.close(window, cx);
                    let what = Op::Typed { who, allow };
                    window.defer(cx, move |window, cx| {
                        open_op(&model, &server, what, window, cx);
                    });
                };
                asked.look_up_then(name, None, then, window, cx);
            });
            // It closes itself once the account is there.
            false
        },
    );
    window::open(asked, dialog, window, cx);
    name.update(cx, |name, cx| name.focus(window, cx));
    name
}

/// The question before someone is made an operator.
enum Op {
    /// Someone of a line, whose account is `known` where the number of the
    /// line can be trusted: else the name is looked up.
    Line {
        name: String,
        known: Option<Account>,
    },
    /// The account that was found for a name that was typed, which may be put
    /// on the whitelist along with it.
    Typed { who: Account, allow: bool },
}

impl Op {
    fn name(&self) -> &str {
        match self {
            Op::Line { name, .. } => name,
            Op::Typed { who, .. } => &who.name,
        }
    }
}

impl Question for Op {
    fn draw(asked: &mut Asked<Op>, _: &mut Window, _: &mut Context<Asked<Op>>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("people-op-text", "관리자 명령어를 쓸 수 있습니다.")),
            )
            .children(asked.unfound.clone().map(|why| {
                div()
                    .text_color(color::FAIL)
                    .child(line("people-op-unfound", why))
            }))
            .into_any_element()
    }
}

/// Asks before OP is given to `name`, whose account is `known` if the number can
/// be trusted.
pub(super) fn ask_op(
    model: &Entity<AppModel>,
    server: &str,
    name: &str,
    known: Option<Account>,
    window: &mut Window,
    cx: &mut App,
) {
    let name = name.to_string();
    open_op(model, server, Op::Line { name, known }, window, cx);
}

fn open_op(model: &Entity<AppModel>, server: &str, what: Op, window: &mut Window, cx: &mut App) {
    let title = format!("{}에게 OP를 줄까요?", what.name());
    let asked = window::asked(model, server, what, window, cx);
    let (state, answered) = (asked.clone(), asked.clone());
    let dialog = dialog(title).cancel_first().checked_action(
        move |cx| state.read(cx).answer(GIVE, true, cx),
        BtnStyle::Primary,
        move |window, cx| {
            answered.update(cx, |asked, cx| match &asked.what {
                Op::Line { name, known } => {
                    let (name, row) = (name.clone(), known.clone());
                    asked.look_up(name, row, Act::Op, window, cx);
                }
                Op::Typed { who, allow } => {
                    let (who, allow) = (who.clone(), *allow);
                    asked.change(
                        Act::Add {
                            who,
                            allow,
                            op: true,
                        },
                        cx,
                    );
                    asked.close(window, cx);
                }
            });
            // It closes itself once it is done.
            false
        },
    );
    window::open(asked, dialog, window, cx);
}

impl PeoplePage {
    /// Why nothing can be added in the tab that is chosen: `None` if something
    /// can.
    fn add_blocked(&self, cx: &App) -> Option<Option<SharedString>> {
        let (Some(server), Some(_)) = (self.server.as_deref(), self.people()) else {
            return Some(None);
        };
        if let Some(held) = self.model.read(cx).people_held(server) {
            return Some(Some(Held::why(held).into()));
        }
        // With two lists, one of them is enough.
        let lists: &[List] = match self.tab() {
            Tab::All => &[List::Whitelist, List::Ops],
            tab => tab.lists(),
        };
        let unread = lists.iter().all(|list| self.is_unread(*list));
        unread.then(|| lists.first().map(|list| text::unreadable(*list).into()))
    }

    pub(super) fn add_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = self.tab();
        let (label, style) = match tab {
            Tab::All | Tab::Allowed => ("유저 추가", BtnStyle::Primary),
            Tab::Ops => ("OP 추가", BtnStyle::Primary),
            Tab::Banned => ("밴 추가", BtnStyle::Secondary),
        };
        let blocked = self.add_blocked(cx);
        let page = cx.entity().downgrade();
        let add = button("user-add", label, style)
            .icon(IconName::Plus)
            .disabled(blocked.is_some())
            .on_click(move |_, window, cx| {
                let _ = page.update(cx, |page, cx| page.open_add(window, cx));
            });
        match blocked.flatten() {
            Some(why) => add.reason(why),
            None => add,
        }
    }

    /// Opens the window that the tab adds with, and gives its first field.
    pub(super) fn open_add(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<InputState>> {
        let (server, people) = (self.server.as_deref()?, self.people()?);
        Some(match self.tab() {
            Tab::Banned => ban::open_add(&self.model, server, &people.unread, window, cx),
            tab => open_add(&self.model, server, tab, &people.unread, window, cx),
        })
    }
}

impl PeoplePage {
    /// Opens the window that `--demo` asks a picture of, once the lines are
    /// drawn and the window has its size.
    pub(super) fn show_demo_window(
        &mut self,
        demo: PeopleDemo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match demo {
            PeopleDemo::AddBan => self.choose_tab(Tab::Banned, cx),
            PeopleDemo::WhitelistQuestion => self.choose_tab(Tab::Allowed, cx),
            _ => {}
        }
        cx.spawn_in(window, async move |page, cx| {
            cx.background_executor().timer(motion::TOAST / 4).await;
            let _ = page.update_in(cx, |page, window, cx| page.demo_window(demo, window, cx));
        })
        .detach();
    }

    fn demo_window(&mut self, demo: PeopleDemo, window: &mut Window, cx: &mut Context<Self>) {
        match demo {
            PeopleDemo::Add | PeopleDemo::AddBan => {
                self.open_add(window, cx);
            }
            PeopleDemo::AddWrong => {
                if let Some(name) = self.open_add(window, cx) {
                    name.update(cx, |name, cx| name.set_value("민들레", window, cx));
                }
            }
            PeopleDemo::WhitelistQuestion => self.switch_whitelist(true, window, cx),
            PeopleDemo::Ban | PeopleDemo::OpQuestion => {
                let Some(server) = self.server.clone() else {
                    return;
                };
                let name = match demo {
                    PeopleDemo::Ban => "gorani_22",
                    _ => "BamBird",
                };
                let known = self.people().and_then(|people| {
                    let person = people.persons.iter().find(|person| person.name == name)?;
                    Some(Account {
                        name: person.name.clone(),
                        uuid: person.uuid?,
                    })
                });
                match demo {
                    PeopleDemo::Ban => ban::ask(&self.model, &server, name, known, window, cx),
                    _ => ask_op(&self.model, &server, name, known, window, cx),
                }
            }
            _ => {}
        }
    }
}
