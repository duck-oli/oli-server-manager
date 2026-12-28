//! The menu of a player, of a line of the page of players and of one who is
//! there on the overview, and that of a banned address.

use gpui_kit::{App, Entity, Pixels, Point, Window};
use mcsm_core::{
    people::{Account, Person, is_player_name, lists::List},
    run::RunState,
};
use mcsm_ui::{IconName, context_menu, menu_entry};

use super::text;
use crate::app::{Act, AppModel, Held, Line};

/// Why the line `line` of `server` cannot be changed now.
pub(super) fn held(model: &AppModel, server: &str, line: &Line) -> Option<&'static str> {
    let held = model.people_held(server).map(Held::why);
    held.or_else(|| model.player_doing(server, line).map(text::doing))
}

/// The commands take no address of the new kind.
pub(super) fn new_kind(model: &AppModel, server: &str, ip: &str) -> Option<&'static str> {
    (ip.contains(':') && running(model, server)).then_some("서버를 끈 뒤에 풀 수 있습니다")
}

/// Whether commands reach the server.
pub(super) fn running(model: &AppModel, server: &str) -> bool {
    let item = model.servers().iter().find(|item| item.id == server);
    let view = item.and_then(|item| item.view());
    view.is_some_and(|view| matches!(view.state, RunState::Running { .. }))
}

/// Opens the menu of `person` at `at`. `unread` are the lists of which nothing is
/// known, and which cannot be changed.
pub(crate) fn open(
    model: &Entity<AppModel>,
    server: &str,
    person: &Person,
    unread: &[List],
    at: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let read = model.read(cx);
    let held = held(read, server, &Line::Player(person.name.clone()));
    let is_there = person.online && running(read, server);
    let reason = |list: Option<List>| {
        let unread = list.filter(|list| unread.contains(list));
        held.map(str::to_string)
            .or_else(|| unread.map(text::unreadable))
    };
    let entry = |id: &'static str, label: &'static str, icon: IconName, act: Act| {
        let (model, server) = (model.clone(), server.to_string());
        menu_entry(id, label, icon, move |_, cx| {
            model.update(cx, |model, cx| {
                model.change_player(&server, act.clone(), cx)
            });
        })
    };
    // Who is on a list has a number.
    let who = person.uuid.map(|uuid| Account {
        name: person.name.clone(),
        uuid,
    });

    let mut menu = context_menu(person.name.clone());
    if let Some(who) = who.clone().filter(|_| person.op.is_some()) {
        let off = entry("people-deop", "OP 빼기", IconName::Shield, Act::Deop(who));
        menu = menu.entry(off.reason(reason(Some(List::Ops))));
    }
    let list = Some(List::Whitelist);
    match who.clone().filter(|_| person.allowed) {
        Some(who) => {
            let act = Act::Disallow(who);
            let out = entry(
                "people-disallow",
                "화이트리스트에서 빼기",
                IconName::Check,
                act,
            );
            menu = menu.entry(out.reason(reason(list)));
        }
        None => {
            let act = Act::Allow {
                name: person.name.clone(),
                known: who.clone().filter(|_| person.trusted),
            };
            let no_name =
                (!is_player_name(&person.name)).then(|| "마인크래프트 이름이 아닙니다".to_string());
            let in_list = entry("people-allow", "화이트리스트에 넣기", IconName::Check, act);
            menu = menu.entry(in_list.reason(reason(list).or(no_name)));
        }
    }

    let banned = who.filter(|_| person.ban.is_some());
    if is_there || banned.is_some() {
        menu = menu.split();
    }
    if is_there {
        let act = Act::Kick(person.name.clone());
        let kick = entry("people-kick", "내보내기", IconName::LogOut, act);
        menu = menu.entry(kick.reason(reason(None)));
    }
    if let Some(who) = banned {
        let pardon = entry(
            "people-pardon",
            "밴 풀기",
            IconName::Undo2,
            Act::Pardon(who),
        );
        menu = menu.entry(pardon.reason(reason(Some(List::Banned))));
    }
    menu.open(at, window, cx);
}

/// Opens the menu of the banned address `ip` at `at`.
pub(super) fn open_address(
    model: &Entity<AppModel>,
    server: &str,
    ip: &str,
    unread: &[List],
    at: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let read = model.read(cx);
    let why = held(read, server, &Line::Address(ip.to_string()))
        .map(str::to_string)
        .or_else(|| {
            let unread = unread.contains(&List::BannedIps);
            unread.then(|| text::unreadable(List::BannedIps))
        })
        .or_else(|| new_kind(read, server, ip).map(str::to_string));
    let (model, server) = (model.clone(), server.to_string());
    let act = Act::PardonIp(ip.to_string());
    let pardon = menu_entry(
        "people-pardon",
        "밴 풀기",
        IconName::Undo2,
        move |_, cx| {
            model.update(cx, |model, cx| {
                model.change_player(&server, act.clone(), cx)
            });
        },
    );
    let menu = context_menu(ip.to_string()).entry(pardon.reason(why));
    menu.open(at, window, cx);
}
