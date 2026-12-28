//! The card with the switch of the whitelist, and the question before it is
//! turned on while someone is there who is not on it. The switch shows what the
//! settings say, and what the game does where they do not: the app never turns
//! it on or off unasked.

use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement as _, Styled as _, Window, div,
};
use mcsm_core::people::{Account, People, whitelist_by_default};
use mcsm_ui::{
    BtnStyle, card, dialog, switch,
    tokens::{StyledText as _, color, size, text as style},
};

use super::{
    PeoplePage, menu, text,
    window::{self, Asked, Question},
};
use crate::{
    app::{Act, AppModel, Held, Line},
    pages::topic,
    shell::line,
};

const TITLE: &str = "화이트리스트 사용";
const ALONE: &str = "그냥 켜기";
const TOGETHER: &str = "함께 넣고 켜기";

/// The question before it is turned on.
struct Left {
    /// Who was on the list when the switch was pressed.
    allowed: Vec<String>,
    /// The accounts of those who were there whose numbers can be trusted.
    known: Vec<Account>,
}

impl Left {
    fn new(people: &People) -> Left {
        let persons = people.persons.iter();
        let allowed = persons.clone().filter(|person| person.allowed);
        let known = persons.filter(|person| person.online && person.trusted);
        Left {
            allowed: allowed.map(|person| person.name.clone()).collect(),
            known: known
                .filter_map(|person| {
                    Some(Account {
                        name: person.name.clone(),
                        uuid: person.uuid?,
                    })
                })
                .collect(),
        }
    }
}

/// Who is there now and was not on the list.
fn left_out(model: &AppModel, server: &str, allowed: &[String]) -> Vec<String> {
    if !menu::running(model, server) {
        return Vec::new();
    }
    let item = model.servers().iter().find(|item| item.id == server);
    let view = item.and_then(|item| item.view());
    let there = view.map_or(&[][..], |view| &view.overview.players.names);
    there
        .iter()
        .filter(|name| !allowed.contains(name))
        .cloned()
        .collect()
}

impl Question for Left {
    fn draw(asked: &mut Asked<Left>, _: &mut Window, cx: &mut Context<Asked<Left>>) -> AnyElement {
        let names = left_out(asked.model.read(cx), &asked.server, &asked.what.allowed);
        let said = (!names.is_empty()).then(|| {
            let names = names.join(", ");
            format!("지금 접속한 {names}{} 목록에 없습니다.", topic(&names))
        });
        div()
            .text_color(color::DIM)
            .children(said.map(|said| line("people-whitelist-left", said)))
            .into_any_element()
    }

    /// Nobody is missing any more, or the server is off: the switch was not
    /// turned.
    fn over(asked: &Asked<Left>, cx: &App) -> bool {
        let model = asked.model.read(cx);
        let item = model.servers().iter().find(|item| item.id == asked.server);
        let view = item.and_then(|item| item.view());
        let off = view.is_some_and(|view| view.state.is_off());
        let none = left_out(model, &asked.server, &asked.what.allowed).is_empty();
        off || (menu::running(model, &asked.server) && none)
    }
}

/// Asks what to do with those who are there and not on the list.
fn ask(model: &Entity<AppModel>, server: &str, people: &People, window: &mut Window, cx: &mut App) {
    let asked = window::asked(model, server, Left::new(people), window, cx);
    let (alone, together) = (asked.clone(), asked.clone());
    let (first, second) = (asked.clone(), asked.clone());
    let dialog = dialog("화이트리스트를 켤까요?")
        .cancel_first()
        .checked_action(
            move |cx| first.read(cx).answer(ALONE, true, cx),
            BtnStyle::Secondary,
            move |_, cx| {
                alone.update(cx, |asked, cx| asked.change(Act::WhitelistOn(true), cx));
                true
            },
        )
        .checked_action(
            move |cx| second.read(cx).answer(TOGETHER, true, cx),
            BtnStyle::Primary,
            move |_, cx| {
                together.update(cx, |asked, cx| {
                    let names = left_out(asked.model.read(cx), &asked.server, &asked.what.allowed);
                    if names.is_empty() {
                        asked.change(Act::WhitelistOn(true), cx);
                        return;
                    }
                    let known = &asked.what.known;
                    let people = names.into_iter().map(|name| {
                        let who = known.iter().find(|who| who.name == name).cloned();
                        (name, who)
                    });
                    let (people, server) = (people.collect(), asked.server.clone());
                    asked.model.update(cx, |model, cx| {
                        model.turn_whitelist_on_with(&server, people, cx);
                    });
                });
                true
            },
        );
    window::open(asked, dialog, window, cx);
}

impl PeoplePage {
    /// The card of the switch, once it is read what it is set to.
    pub(super) fn whitelist_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let server = self.server.as_deref()?;
        let people = self.people()?;
        let model = self.model.read(cx);
        let selected = model.selected()?;
        let game = &selected.view()?.config.game;
        let on = people
            .whitelist_on
            .unwrap_or_else(|| whitelist_by_default(game));
        let busy = model.player_doing(server, &Line::Whitelist);
        let held = model.people_held(server);
        let under = match (busy, held) {
            (Some(doing), _) => text::doing(doing),
            (None, Some(held)) => Held::why(held),
            (None, None) if on => "목록에 있는 사람만 접속할 수 있습니다",
            (None, None) => "지금은 누구나 접속할 수 있습니다",
        };
        let page = cx.entity().downgrade();
        let disabled = busy.is_some() || held.is_some();
        let pressed = switch("user-whitelist", TITLE, on).disabled(disabled);
        // Why it cannot be turned is of the switch, not only written beside it.
        let pressed = match disabled {
            true => pressed.reason(under),
            false => pressed,
        };
        let pressed = pressed.on_change(move |on, window, cx| {
            let _ = page.update(cx, |page, cx| page.switch_whitelist(on, window, cx));
        });
        let words = div()
            .flex_1()
            .min_w_0()
            // Read with the switch, which is called the same.
            .child(div().text(style::HEADING).child(TITLE))
            .child(
                div()
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(line("user-whitelist-under", under)),
            );
        let card = card()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTENT_GAP)
            .px(size::CONTENT_CARD_PAD_LEFT)
            .py(size::CONTENT_GAP)
            .mb(size::CONTENT_GAP)
            .child(words)
            .child(pressed);
        Some(card.into_any_element())
    }

    /// The switch was pressed.
    pub(super) fn switch_whitelist(
        &mut self,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(server), Some(people)) = (self.server.as_deref(), self.people()) else {
            return;
        };
        let asks = on && {
            let left = Left::new(people);
            !left_out(self.model.read(cx), server, &left.allowed).is_empty()
        };
        if asks {
            ask(&self.model, server, people, window, cx);
        } else {
            let server = server.to_string();
            self.model.update(cx, |model, cx| {
                model.change_player(&server, Act::WhitelistOn(on), cx);
            });
        }
    }
}
