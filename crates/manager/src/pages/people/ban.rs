//! The windows that ban: that of someone of a line, and that which takes a name
//! or an address that is typed.

use std::net::IpAddr;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    SharedString, Styled as _, Window, div,
};
use mcsm_core::people::{Account, is_player_name, lists::List, reason_of};
use mcsm_ui::{
    BtnStyle, InputState, checkbox, dialog,
    tokens::{color, size},
};

use super::{
    text,
    window::{self, Asked, Question, named_field},
};
use crate::{
    app::{Act, AppModel},
    pages::object,
    shell::line,
};

const REASON: &str = "이유 (안 적어도 됨)";
const NAME_OR_IP: &str = "이름 또는 IP";
const BAN: &str = "밴";

/// Why the reason that is typed will not do.
fn wrong_reason(reason: &Entity<InputState>, cx: &App) -> Option<SharedString> {
    let wrong = reason_of(&reason.read(cx).value()).is_err();
    wrong.then(|| "한 줄로 200자까지 적으세요".into())
}

fn reason_typed(reason: &Entity<InputState>, cx: &App) -> Option<String> {
    reason_of(&reason.read(cx).value()).ok().flatten()
}

/// The window that bans someone of a line.
struct Ban {
    name: String,
    /// Where the number of the line can be trusted: else the name is looked up.
    known: Option<Account>,
    reason: Entity<InputState>,
    with_ip: bool,
}

/// Whether the one of this name is there now, whose address can then be banned.
fn there(asked: &Asked<Ban>, cx: &App) -> bool {
    let model = asked.model.read(cx);
    let item = model.servers().iter().find(|item| item.id == asked.server);
    let view = item.and_then(|item| item.view());
    let names = view.map(|view| &view.overview.players.names);
    asked.running(cx) && names.is_some_and(|names| names.contains(&asked.what.name))
}

impl Question for Ban {
    fn draw(asked: &mut Asked<Ban>, _: &mut Window, cx: &mut Context<Asked<Ban>>) -> AnyElement {
        let wrong = wrong_reason(&asked.what.reason, cx);
        let searching = asked.searching();
        let field = named_field(REASON, &asked.what.reason, wrong, searching);
        let with_ip = there(asked, cx).then(|| {
            let this = cx.entity().downgrade();
            checkbox("ban-ip", "IP도 밴", asked.what.with_ip)
                .disabled(searching)
                .on_change(move |on, _, cx| {
                    let _ = this.update(cx, |asked, cx| {
                        asked.what.with_ip = on;
                        cx.notify();
                    });
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(field)
            .children(with_ip)
            // Why no account was found is of the name, not of the reason.
            .children(asked.unfound.clone().map(|why| {
                div()
                    .text_color(color::FAIL)
                    .child(line("people-ban-unfound", why))
            }))
            .into_any_element()
    }
}

/// Opens the window that bans `name`, whose account is `known` if the number can
/// be trusted.
pub(super) fn ask(
    model: &Entity<AppModel>,
    server: &str,
    name: &str,
    known: Option<Account>,
    window: &mut Window,
    cx: &mut App,
) {
    let reason = cx.new(|cx| InputState::new(window, cx));
    let what = Ban {
        name: name.to_string(),
        known,
        reason: reason.clone(),
        with_ip: false,
    };
    let asked = window::asked(model, server, what, window, cx);
    asked.update(cx, |asked, cx| asked.hear(&reason, window, cx));
    let (state, answered) = (asked.clone(), asked.clone());
    let dialog = dialog(format!("{name}{} 밴할까요?", object(name))).checked_action(
        move |cx| {
            let asked = state.read(cx);
            let ready = wrong_reason(&asked.what.reason, cx).is_none();
            asked.answer(BAN, ready, cx)
        },
        BtnStyle::Primary,
        move |window, cx| {
            answered.update(cx, |asked, cx| {
                let ready = wrong_reason(&asked.what.reason, cx).is_none();
                if !asked.answer(BAN, ready, cx).1 {
                    return false;
                }
                let reason = reason_typed(&asked.what.reason, cx);
                let ip = asked.what.with_ip && there(asked, cx);
                match asked.what.known.clone() {
                    Some(who) => {
                        asked.change(Act::Ban { who, reason, ip }, cx);
                        true
                    }
                    None => {
                        let name = asked.what.name.clone();
                        let act = move |who| Act::Ban { who, reason, ip };
                        asked.look_up(name, act, window, cx);
                        false
                    }
                }
            })
        },
    );
    window::open(asked, dialog, window, cx);
    reason.update(cx, |reason, cx| reason.focus(window, cx));
}

/// The window that bans what is typed.
struct NewBan {
    who: Entity<InputState>,
    reason: Entity<InputState>,
    unread: Vec<List>,
}

/// What the typed text names.
enum Target {
    Nothing,
    Name(String),
    Address(IpAddr),
}

/// Whom a ban of what is typed would be of, or why it cannot be.
fn target(asked: &Asked<NewBan>, cx: &App) -> Result<Target, SharedString> {
    let typed = window::typed(&asked.what.who, cx);
    let unreadable = |list| match asked.what.unread.contains(&list) {
        true => Err(SharedString::from(text::unreadable(list))),
        false => Ok(()),
    };
    if typed.is_empty() {
        return Ok(Target::Nothing);
    }
    if let Ok(address) = typed.parse::<IpAddr>() {
        unreadable(List::BannedIps)?;
        // The commands take no address of the new kind.
        if address.is_ipv6() && asked.running(cx) {
            return Err("서버를 끈 뒤에 밴할 수 있습니다".into());
        }
        return Ok(Target::Address(address));
    }
    if !is_player_name(&typed) {
        return Err("이름이나 IP를 확인하세요".into());
    }
    unreadable(List::Banned)?;
    Ok(Target::Name(typed))
}

fn ready(asked: &Asked<NewBan>, cx: &App) -> bool {
    let named = !matches!(target(asked, cx), Ok(Target::Nothing) | Err(_));
    named && wrong_reason(&asked.what.reason, cx).is_none()
}

impl Question for NewBan {
    fn draw(
        asked: &mut Asked<NewBan>,
        _: &mut Window,
        cx: &mut Context<Asked<NewBan>>,
    ) -> AnyElement {
        let wrong = asked.unfound.clone().or_else(|| target(asked, cx).err());
        let searching = asked.searching();
        let what = &asked.what;
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(named_field(NAME_OR_IP, &what.who, wrong, searching))
            .child(named_field(
                REASON,
                &what.reason,
                wrong_reason(&what.reason, cx),
                searching,
            ))
            .into_any_element()
    }
}

/// Opens the window that bans a name or an address, and gives the field that
/// takes it.
pub(super) fn open_add(
    model: &Entity<AppModel>,
    server: &str,
    unread: &[List],
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let who = cx.new(|cx| InputState::new(window, cx));
    let reason = cx.new(|cx| InputState::new(window, cx));
    let what = NewBan {
        who: who.clone(),
        reason: reason.clone(),
        unread: unread.to_vec(),
    };
    let asked = window::asked(model, server, what, window, cx);
    asked.update(cx, |asked, cx| {
        asked.hear(&who, window, cx);
        asked.hear(&reason, window, cx);
    });
    let (state, answered) = (asked.clone(), asked.clone());
    let dialog = dialog("밴 추가").checked_action(
        move |cx| {
            let asked = state.read(cx);
            asked.answer(BAN, ready(asked, cx), cx)
        },
        BtnStyle::Primary,
        move |window, cx| {
            answered.update(cx, |asked, cx| {
                if !asked.answer(BAN, ready(asked, cx), cx).1 {
                    return false;
                }
                let reason = reason_typed(&asked.what.reason, cx);
                match target(asked, cx) {
                    Ok(Target::Address(ip)) => {
                        asked.change(Act::BanIp { ip, reason }, cx);
                        true
                    }
                    Ok(Target::Name(name)) => {
                        let act = move |who| Act::Ban {
                            who,
                            reason,
                            ip: false,
                        };
                        asked.look_up(name, act, window, cx);
                        false
                    }
                    Ok(Target::Nothing) | Err(_) => false,
                }
            })
        },
    );
    window::open(asked, dialog, window, cx);
    who.update(cx, |who, cx| who.focus(window, cx));
    who
}
