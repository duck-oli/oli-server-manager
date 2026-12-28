//! The menu of a player, of a line of the page of players and of one who is
//! there on the overview.

use gpui_kit::{App, Entity, Pixels, Point, Window};
use mcsm_core::{
    people::{Account, Person, is_player_name, lists::List},
    run::RunState,
};
use mcsm_ui::{IconName, context_menu, menu_entry};

use super::text;
use crate::app::{Act, AppModel, Line};

/// Why nothing of the players of `server` can be changed now.
pub(super) fn blocked(model: &AppModel, server: &str) -> Option<&'static str> {
    let item = model.servers().iter().find(|item| item.id == server)?;
    match item.view()?.state {
        RunState::Starting { .. } => Some("서버를 켜는 중입니다"),
        RunState::Stopping { .. } => Some("서버를 끄는 중입니다"),
        RunState::Left { .. } => Some("구동기 밖에서 켜져 있습니다"),
        RunState::Unknown => Some("확인하고 있습니다"),
        _ if model.busy_starting(server) => Some("서버를 켜는 중입니다"),
        _ => None,
    }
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
    let held = blocked(read, server).or_else(|| {
        let line = Line::Player(person.name.clone());
        read.player_doing(server, &line).map(|_| "바꾸는 중입니다")
    });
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
