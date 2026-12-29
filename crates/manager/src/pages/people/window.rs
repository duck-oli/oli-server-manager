//! What the windows of the page of players and of the menu have in common. A
//! window is about one server, the one it was opened for: it goes when another
//! one comes to the front, or that one cannot be read any more. It stays while
//! the account of a name is looked up, and whoever cancels it meanwhile has
//! asked for nothing.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window,
    component::{WindowExt as _, dialog::DialogId, input::InputEvent},
    div,
};
use mcsm_core::{
    people::{Account, Found},
    run::RunState,
};
use mcsm_ui::{
    Dialog, InputState, Surface, text_input,
    tokens::{StyledText as _, color, size, text},
};

use crate::{
    app::{Act, AppModel, Held, NO_SUCH_PLAYER, OTHER_ACCOUNT, no_number_fix},
    messages::{explain, kind_of},
    shell::line,
};

const SEARCHING: &str = "찾는 중";

/// What one window asks about.
pub(super) trait Question: Sized + 'static {
    /// Between the title and the answers.
    fn draw(
        asked: &mut Asked<Self>,
        window: &mut Window,
        cx: &mut Context<Asked<Self>>,
    ) -> AnyElement;

    /// Whether there is nothing left to ask, and the window goes unanswered.
    fn over(_asked: &Asked<Self>, _cx: &App) -> bool {
        false
    }
}

/// A window that is open.
pub(super) struct Asked<Q> {
    pub(super) model: Entity<AppModel>,
    /// The server it was opened for. Nothing is done to another one.
    pub(super) server: String,
    pub(super) what: Q,
    /// Why no account was found for what is typed.
    pub(super) unfound: Option<SharedString>,
    search: Option<Task<()>>,
    dialog: Option<DialogId>,
    _watching: Subscription,
    heard: Vec<Subscription>,
}

/// A window about `what`, which is not shown until it is [`open`]ed.
pub(super) fn asked<Q: Question>(
    model: &Entity<AppModel>,
    server: &str,
    what: Q,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Asked<Q>> {
    cx.new(|cx| Asked {
        model: model.clone(),
        server: server.to_string(),
        what,
        unfound: None,
        search: None,
        dialog: None,
        _watching: cx.observe_in(model, window, |asked: &mut Asked<Q>, model, window, cx| {
            let selected = model.read(cx).selected();
            let front = selected.filter(|item| item.view().is_some());
            let front = front.map(|item| item.id.as_str());
            if front != Some(asked.server.as_str()) || Q::over(asked, cx) {
                asked.close(window, cx);
            }
            cx.notify();
        }),
        heard: Vec::new(),
    })
}

/// Shows the window, with the answers `dialog` has.
pub(super) fn open<Q: Question>(
    asked: Entity<Asked<Q>>,
    dialog: Dialog,
    window: &mut Window,
    cx: &mut App,
) {
    let (body, cancelled) = (asked.clone(), asked.clone());
    let id = dialog
        .body(move |_, _| body.clone())
        .on_cancel(move |_, cx| cancelled.update(cx, |asked, _| asked.search = None))
        .open(window, cx);
    asked.update(cx, |asked, _| asked.dialog = Some(id));
}

impl<Q: Question> Asked<Q> {
    /// Goes by what is typed into `input`.
    pub(super) fn hear(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let heard = cx.subscribe_in(input, window, |asked, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                asked.unfound = None;
                cx.notify();
            }
        });
        self.heard.push(heard);
    }

    pub(super) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search = None;
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    pub(super) fn searching(&self) -> bool {
        self.search.is_some()
    }

    /// The answer's label, and whether it can be given: not while the server
    /// takes no change, nor while a name is looked up, nor if `ready` is not.
    pub(super) fn answer(
        &self,
        label: &'static str,
        ready: bool,
        cx: &App,
    ) -> (SharedString, bool) {
        let held = self.held(cx).is_some();
        match self.searching() {
            true => (SEARCHING.into(), false),
            false => (label.into(), ready && !held),
        }
    }

    /// Why nothing of the players of the server can be changed now.
    pub(super) fn held(&self, cx: &App) -> Option<Held> {
        self.model.read(cx).people_held(&self.server)
    }

    /// Whether commands reach the server.
    pub(super) fn running(&self, cx: &App) -> bool {
        super::menu::running(self.model.read(cx), &self.server)
    }

    pub(super) fn change(&self, act: Act, cx: &mut Context<Self>) {
        let server = self.server.clone();
        self.model
            .update(cx, |model, cx| model.change_player(&server, act, cx));
    }

    /// Looks up whose the name is, and then does what `then` makes of the
    /// account and closes. The window stays where there is none to be had.
    /// `row` is the account of the row the name was taken from: nothing is done
    /// if the name has passed to another one since.
    pub(super) fn look_up(
        &mut self,
        name: String,
        row: Option<Account>,
        then: impl FnOnce(Account) -> Act + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let then = move |who, asked: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            asked.change(then(who), cx);
            asked.close(window, cx);
        };
        self.look_up_then(name, row, then, window, cx);
    }

    /// [`Asked::look_up`] where the account is not all that is needed: what is
    /// done with it, and with the window, is up to `then`.
    pub(super) fn look_up_then(
        &mut self,
        name: String,
        row: Option<Account>,
        then: impl FnOnce(Account, &mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.searching() {
            return;
        }
        self.unfound = None;
        // A name of a bridge is asked of no one outside.
        let bridged = name.starts_with('.');
        let backend = self.model.read(cx).backend();
        let number = row.as_ref().map(|who| who.uuid);
        let found = match row {
            Some(who) => backend.player_anew(&self.server, who),
            None => backend.find_player(&self.server, name),
        };
        self.search = Some(cx.spawn_in(window, async move |asked, cx| {
            let found = found.await;
            let _ = asked.update_in(cx, |asked, window, cx| {
                asked.search = None;
                cx.notify();
                let off = asked.model.read(cx).servers().iter().any(|item| {
                    let state = item.view().map(|view| &view.state);
                    item.id == asked.server && state.is_some_and(RunState::is_off)
                });
                asked.unfound = match found {
                    Ok(Found::Account(who)) if number.is_some_and(|number| number != who.uuid) => {
                        Some(OTHER_ACCOUNT.into())
                    }
                    Ok(Found::Account(who)) => {
                        then(who, asked, window, cx);
                        None
                    }
                    Ok(Found::NoSuchPlayer) => Some(NO_SUCH_PLAYER.into()),
                    Ok(Found::StartFirst) => Some(no_number_fix(off, bridged).into()),
                    Err(error) => {
                        tracing::warn!(
                            server = %asked.server,
                            kind = kind_of(&error),
                            "cannot look for a player"
                        );
                        let why = explain(&error);
                        Some(
                            format!("{} {}", why.what, why.fix)
                                .trim()
                                .to_string()
                                .into(),
                        )
                    }
                };
            });
        }));
        cx.notify();
    }
}

impl<Q: Question> Render for Asked<Q> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let held = self.held(cx).map(Held::why);
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(Q::draw(self, window, cx))
            .children(held.map(|why| {
                div()
                    .text(text::CAPTION)
                    .text_color(color::WAIT)
                    .child(line("people-window-held", why))
            }))
    }
}

/// A field with its name above it, and below it why what it holds will not do.
pub(super) fn named_field(
    label: &'static str,
    input: &Entity<InputState>,
    wrong: Option<SharedString>,
    read_only: bool,
) -> impl IntoElement {
    let field = text_input(input, label, Surface::Card).read_only(read_only);
    let field = match wrong {
        Some(why) => field.invalid(why),
        None => field,
    };
    div()
        .flex()
        .flex_col()
        .gap(size::FIELD_ERROR_GAP)
        .child(
            div()
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(label),
        )
        .child(field)
}

/// What is typed into `input`, without the blanks around it.
pub(super) fn typed(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_string()
}
