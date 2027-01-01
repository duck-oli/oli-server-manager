//! What appears above the screen: popups, dialogs and notices.

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui_kit::{
    Anchor, AnyElement, AnyView, App, ClickEvent, Context, ElementId, EntityId, FocusHandle,
    Global, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, KeyboardButton,
    MouseButton, ParentElement as _, Pixels, Point, Render, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, actions,
    anchored,
    base::{
        Button, ElementExt as _, Popover, Root, RootPlugin, Selectable, TOP_PRIORITY,
        TransitionState,
    },
    component::{
        WindowExt as _,
        dialog::{DialogEntrance, DialogId},
    },
    deferred, div,
    prelude::FluentBuilder as _,
};

use crate::{
    controls::{Btn, BtnStyle, SwitchHandler, button, tip},
    icons::{IconName, icon},
    motion::{Rise as _, coming, passing, usable, way},
    tokens::{self, StyledText as _, color, motion, radius, size, text},
    words::whole_words,
};

pub(crate) fn init(cx: &mut App) {
    Root::register_plugin::<ToastHost>(cx, |_, _| ToastHost::default());
    Root::register_plugin::<LayerHost>(cx, |_, _| LayerHost::default());
    // Tab is bound for the whole window: the menu has to take it from there.
    cx.bind_keys([
        KeyBinding::new("tab", LeaveMenu, Some(MENU_KEYS)),
        KeyBinding::new("shift-tab", LeaveMenu, Some(MENU_KEYS)),
    ]);
}

/// What the user would lose if the app ended by itself, in any window.
#[derive(Default)]
struct Holds {
    dialogs: Rc<()>,
    /// A name that is being written, and a notice with a button.
    unfinished: Rc<()>,
    /// How often one of them began or ended.
    changes: Rc<Cell<u64>>,
}

impl Global for Holds {}

/// Kept by one of them until it is gone.
pub(crate) struct Hold {
    _of: Rc<()>,
    changes: Rc<Cell<u64>>,
}

impl Hold {
    fn new(of: &Rc<()>, changes: &Rc<Cell<u64>>) -> Hold {
        changes.set(changes.get() + 1);
        Hold {
            _of: of.clone(),
            changes: changes.clone(),
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.changes.set(self.changes.get() + 1);
    }
}

/// Another number each time a dialog, a name that is written or a notice with a button
/// began or ended: also for who looks only now and then, and saw none of it.
pub fn hold_changes(cx: &App) -> u64 {
    cx.try_global::<Holds>()
        .map_or(0, |holds| holds.changes.get())
}

/// Whether a [`dialog`] is open in any window, also one that is on its way out.
pub fn dialog_is_open(cx: &App) -> bool {
    cx.try_global::<Holds>()
        .is_some_and(|holds| Rc::strong_count(&holds.dialogs) > 1)
}

pub(crate) fn unfinished(cx: &mut App) -> Hold {
    let holds = cx.default_global::<Holds>();
    Hold::new(&holds.unfinished, &holds.changes)
}

/// Whether a name is being written in any window, or a notice there can still be pressed,
/// as one with a way back.
pub fn is_unfinished(cx: &App) -> bool {
    cx.try_global::<Holds>()
        .is_some_and(|holds| Rc::strong_count(&holds.unfinished) > 1)
}

/// What a press that may answer with consent was made with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Press {
    /// The key that went down, which has to be the one that comes up.
    Key(KeyboardButton),
    Mouse,
}

/// The press on an answer that has not been let go yet, and when it began.
type Pressed = Rc<Cell<Option<(Press, Instant)>>>;

/// Holds an answer back that agrees to something the user has not chosen, see
/// [`Dialog::guarded_action`].
#[derive(Clone)]
pub struct Guard {
    /// When what is agreed to came last. `None` while the user chose it.
    since: Rc<Cell<Option<Instant>>>,
    focus: FocusHandle,
}

impl Guard {
    pub fn new(cx: &App) -> Self {
        Self {
            since: Rc::default(),
            focus: cx.focus_handle(),
        }
    }

    /// What is agreed to is another from here on, which the user has not chosen.
    /// The focus goes to the answer.
    pub fn renew(&self, window: &mut Window, cx: &mut App) {
        self.since.set(Some(cx.background_executor().now()));
        self.focus.focus(window, cx);
    }
}

/// Notes in `press` how and when a press on `button` began, if it did so there.
fn watch_press(button: Btn, press: Pressed) -> impl IntoElement {
    let (key, up, mouse, away) = (press.clone(), press.clone(), press.clone(), press);
    div()
        .flex()
        .on_key_down(move |event, _, cx| {
            let stroke = &event.keystroke;
            let activates = match stroke.key.as_str() {
                "enter" => Some(KeyboardButton::Enter),
                "space" => Some(KeyboardButton::Space),
                _ => None,
            };
            match activates.filter(|_| !stroke.modifiers.modified()) {
                None => key.set(None),
                // A repeat is of a press that began before, wherever that was.
                Some(_) if event.is_held => {}
                Some(with) => key.set(Some((Press::Key(with), cx.background_executor().now()))),
            }
        })
        // After the button has answered to it.
        .on_key_up(move |_, _, _| up.set(None))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            mouse.set(Some((Press::Mouse, cx.background_executor().now())));
        })
        .on_mouse_down_out(move |_, _, _| away.set(None))
        .child(button)
}

// Popup

type Content = Box<dyn FnOnce(&mut Window, &mut App) -> AnyElement>;

#[derive(IntoElement)]
pub struct Popup<T: Selectable + IntoElement + 'static> {
    id: ElementId,
    trigger: T,
    content: Content,
    anchor: Anchor,
    width: Option<Pixels>,
    open: Option<bool>,
    menu: bool,
    on_open_change: Option<SwitchHandler>,
}

/// Shows `content` next to `trigger` when that is pressed. Escape or a click
/// elsewhere closes it, and the focus goes back to where it was.
pub fn popover<T, E>(
    id: impl Into<ElementId>,
    trigger: T,
    content: impl FnOnce(&mut Window, &mut App) -> E + 'static,
) -> Popup<T>
where
    T: Selectable + IntoElement + 'static,
    E: IntoElement,
{
    Popup {
        id: id.into(),
        trigger,
        content: Box::new(move |window, cx| content(window, cx).into_any_element()),
        anchor: Anchor::TopLeft,
        width: None,
        open: None,
        menu: false,
        on_open_change: None,
    }
}

impl<T: Selectable + IntoElement + 'static> Popup<T> {
    /// Which corner of the popup touches the trigger.
    pub fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// Lets the caller decide whether it is open; needs `on_open_change`.
    pub fn open(mut self, open: bool) -> Self {
        self.open = Some(open);
        self
    }

    /// Uses compact menu padding and corners, for a list of menu actions.
    pub fn menu(mut self) -> Self {
        self.menu = true;
        self
    }

    pub fn on_open_change(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(handler));
        self
    }
}

/// Whether a popup that has this corner at its button opens upward.
fn opens_up(anchor: Anchor) -> bool {
    matches!(
        anchor,
        Anchor::BottomLeft | Anchor::BottomCenter | Anchor::BottomRight
    )
}

impl<T: Selectable + IntoElement + 'static> RenderOnce for Popup<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (content, width, menu) = (self.content, self.width, self.menu);
        let panel = move |window: &mut Window, cx: &mut App| {
            div()
                .when_some(width, |this, width| this.w(width))
                .p(if menu {
                    size::STEP_GAP
                } else {
                    size::POPUP_PAD
                })
                .rounded(if menu { radius::CONTROL } else { radius::CARD })
                .bg(color::RAISED)
                .text(text::BODY)
                .text_color(color::TEXT)
                .child(content(window, cx))
                .into_any_element()
        };
        let from = if opens_up(self.anchor) {
            size::OPENING
        } else {
            -size::OPENING
        };
        let passing = passing(self.id.clone(), from, Box::new(panel), window, cx);
        let (around, trigger) = (passing.clone(), self.trigger);
        Popover::new(self.id)
            .anchor(self.anchor)
            .offset(size::POPUP_GAP)
            .when_some(self.open, |this, open| this.open(open))
            .when_some(self.on_open_change, |this, handler| {
                this.on_open_change(move |open, window, cx| handler(*open, window, cx))
            })
            .trigger_with(move |open, _, _| {
                let open = trigger.is_open() || open;
                around.around(trigger.open(open)).into_any_element()
            })
            .content(move |_, window, cx| passing.open(window, cx))
    }
}

// Dialog

type PlainHandler = Rc<dyn Fn(&mut Window, &mut App)>;
type Body = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;
/// Whether a question still is of what there is, and what is asked in its place.
type Stands = (Rc<dyn Fn(&App) -> bool>, PlainHandler);
type ActionHandler = Rc<dyn Fn(&mut Window, &mut App) -> bool>;
/// What an answer is called now, and whether it can be given.
type ActionState = Rc<dyn Fn(&App) -> (SharedString, bool)>;

#[derive(Clone)]
struct Action {
    label: SharedString,
    style: BtnStyle,
    handler: ActionHandler,
    /// Only a press of its own button, once the dialog had time to be seen.
    consent: bool,
    /// For an answer of [`Dialog::guarded_action`].
    guard: Option<Guard>,
    /// For an answer of [`Dialog::live_action`], whose `label` is not shown.
    state: Option<ActionState>,
    /// Since when all it agrees to is seen, where that comes after the dialog does.
    since: Option<Since>,
}

type Since = Rc<dyn Fn(&App) -> Option<Instant>>;

impl Action {
    /// Since when all it agrees to can be read, in a dialog that `came` then. `None` while
    /// it is not there whole.
    fn read_since(&self, came: Instant, cx: &App) -> Option<Instant> {
        match &self.since {
            Some(since) => since(cx).map(|since| since.max(came)),
            None => Some(came),
        }
    }
}

#[must_use = "call `open` to show the dialog"]
pub struct Dialog {
    title: SharedString,
    body: Option<Body>,
    cancel: SharedString,
    cancel_style: BtnStyle,
    aside: Option<Action>,
    actions: Vec<Action>,
    on_cancel: Option<PlainHandler>,
    wide: bool,
    starts_on_cancel: bool,
    stands: Option<Stands>,
}

/// A question in front of the darkened window. Escape and the cancel button
/// close it without doing anything.
pub fn dialog(title: impl Into<SharedString>) -> Dialog {
    Dialog {
        title: title.into(),
        body: None,
        cancel: "취소".into(),
        cancel_style: BtnStyle::Secondary,
        aside: None,
        actions: Vec::new(),
        on_cancel: None,
        wide: false,
        starts_on_cancel: false,
        stands: None,
    }
}

impl Dialog {
    pub fn text(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.body(move |_, _| {
            div()
                .id("dialog-text")
                .test_support()
                .role(Role::Label)
                .aria_label(text.clone())
                .text_color(color::DIM)
                .child(whole_words(text.clone()))
        })
    }

    /// Drawn again whenever the dialog is, so make entities before.
    pub fn body<E: IntoElement>(
        mut self,
        build: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        self.body = Some(Rc::new(move |window, cx| {
            build(window, cx).into_any_element()
        }));
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel = label.into();
        self
    }

    /// For a window that only shows: the button that closes it is its answer.
    pub fn cancel_style(mut self, style: BtnStyle) -> Self {
        self.cancel_style = style;
        self
    }

    /// Adds something that is done from the window and is not an answer to it.
    /// It stands apart, at the left. The dialog closes if `handler` returns
    /// `true`.
    pub fn aside(
        mut self,
        label: impl Into<SharedString>,
        style: BtnStyle,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.aside = Some(Action {
            label: label.into(),
            style,
            handler: Rc::new(handler),
            consent: false,
            guard: None,
            state: None,
            since: None,
        });
        self
    }

    pub fn on_cancel(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(handler));
        self
    }

    /// Uses [`size::DIALOG_WIDE`] for dialogs with wider controls.
    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }

    /// Adds an answer. The dialog closes if `handler` returns `true`. Enter in
    /// a text field gives the first primary answer, but in a dialog that is
    /// [`Dialog::cancel_first`].
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        style: BtnStyle,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.actions.push(Action {
            label: label.into(),
            style,
            handler: Rc::new(handler),
            consent: false,
            guard: None,
            state: None,
            since: None,
        });
        self
    }

    /// An [`Dialog::action`] whose label, and whether it can be given, go by
    /// what is so when the dialog is drawn: `state` is asked then, so whatever
    /// it reads has to draw the dialog anew when it changes. Enter in a text
    /// field gives it as the button does, while it can be given.
    pub fn checked_action(
        mut self,
        state: impl Fn(&App) -> (SharedString, bool) + 'static,
        style: BtnStyle,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.actions.push(Action {
            label: SharedString::default(),
            style,
            handler: Rc::new(handler),
            consent: false,
            guard: None,
            state: Some(Rc::new(state)),
            since: None,
        });
        self
    }

    /// A [`Dialog::checked_action`] that may come to agree to what the user has
    /// not chosen. Once `guard` is renewed, it is given only by a press of its
    /// own button that begins [`motion::ARM`] after that or later, as
    /// [`Dialog::consent`] is, and Enter in a text field leads to the button.
    pub fn guarded_action(
        mut self,
        state: impl Fn(&App) -> (SharedString, bool) + 'static,
        style: BtnStyle,
        guard: &Guard,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self = self.checked_action(state, style, handler);
        if let Some(action) = self.actions.last_mut() {
            action.guard = Some(guard.clone());
        }
        self
    }

    /// Starts with the focus on the cancel button: for a question whose answer
    /// is not to be given by a stray Enter. Enter does only what the button
    /// with the focus does, wherever else it is pressed in the dialog.
    pub fn cancel_first(mut self) -> Self {
        self.starts_on_cancel = true;
        self
    }

    /// Adds an answer that loses something, which is given as [`Dialog::consent`]
    /// is: by a press of its own button that begins once the dialog has been
    /// there to be seen, so that neither a stray Enter nor the second of a
    /// double click gives it. The focus starts on the cancel button.
    pub fn careful_action(
        mut self,
        label: impl Into<SharedString>,
        style: BtnStyle,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.actions.push(Action {
            label: label.into(),
            style,
            handler: Rc::new(handler),
            consent: true,
            guard: None,
            state: None,
            since: None,
        });
        self
    }

    /// A [`Dialog::careful_action`] whose label, and whether it can be given,
    /// go by what is so when the dialog is drawn: `state` is asked then, so
    /// whatever it reads has to draw the dialog anew when it changes.
    pub fn live_action(
        mut self,
        state: impl Fn(&App) -> (SharedString, bool) + 'static,
        style: BtnStyle,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.actions.push(Action {
            label: SharedString::default(),
            style,
            handler: Rc::new(handler),
            consent: true,
            guard: None,
            state: Some(Rc::new(state)),
            since: None,
        });
        self
    }

    /// For the last answer, where what it agrees to comes or changes while the dialog is
    /// there: a press gives it only if it begins once that has been seen for as long as a
    /// new dialog has to be. `since` tells from when it was all there, `None` if it is not.
    pub fn read_since(mut self, since: impl Fn(&App) -> Option<Instant> + 'static) -> Self {
        if let Some(action) = self.actions.last_mut() {
            action.since = Some(Rc::new(since));
        }
        self
    }

    /// For a question about something that can be another by the time it is
    /// answered. Once `stands` is not so any more it closes, no answer to it
    /// counts, however it is given, and `anew` asks in its place, unless the
    /// user closes it first. What `stands` reads has to draw the
    /// dialog anew when it changes.
    pub fn stands_while(
        mut self,
        stands: impl Fn(&App) -> bool + 'static,
        anew: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.stands = Some((Rc::new(stands), Rc::new(anew)));
        self
    }

    /// Adds the answer that agrees to something for the user, which only they
    /// can give: by a press that begins on its own button once the dialog has
    /// been there for [`motion::ARM`]. A click that began and ends on it, or
    /// Enter or Space that went down anew with the focus on it and came up
    /// there; not the second of a double click, and no key or button that was
    /// down before. The focus starts on the cancel button, and the dialog
    /// closes with the answer.
    pub fn consent(
        self,
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.careful_action(label, BtnStyle::Primary, move |window, cx| {
            handler(window, cx);
            true
        })
    }

    /// Gives the id to close it by, for when what it asks about is over.
    pub fn open(self, window: &mut Window, cx: &mut App) -> DialogId {
        let Self {
            title,
            body,
            cancel,
            cancel_style,
            aside,
            actions,
            on_cancel,
            wide,
            starts_on_cancel,
            stands: is_of,
        } = self;
        // An answer may open the next dialog, so each one closes itself and
        // not whichever is on top.
        let own_id = Rc::new(Cell::new(None));
        // It has come, or it goes.
        let stands = Rc::new(Cell::new(false));
        let closed = Rc::new(Cell::new(false));
        let close = {
            let (own_id, stands) = (own_id.clone(), stands.clone());
            let closed = closed.clone();
            move |window: &mut Window, cx: &mut App| {
                stands.set(true);
                closed.set(true);
                if let Some(id) = own_id.get() {
                    window.close_dialog_by_id(id, cx);
                }
            }
        };
        // Whether it is not of what there is any more: then it goes, and the
        // next one comes, once.
        let is_over: ActionHandler = {
            let (close, closed) = (close.clone(), closed.clone());
            let goes = Rc::new(Cell::new(false));
            Rc::new(move |window, cx| {
                let Some((stands, anew)) = &is_of else {
                    return false;
                };
                if closed.get() || goes.get() || stands(cx) {
                    return closed.get() || goes.get();
                }
                goes.set(true);
                let (close, anew) = (close.clone(), anew.clone());
                let closed = closed.clone();
                window.defer(cx, move |window, cx| {
                    // Closed by the user meanwhile: nobody wants another.
                    if closed.get() {
                        return;
                    }
                    close(window, cx);
                    anew(window, cx);
                });
                true
            })
        };
        let came = cx.background_executor().now();
        // Of each answer, the press on it that has not been let go yet.
        let presses: Vec<Pressed> = actions.iter().map(|_| Rc::default()).collect();
        let cancel_focus = (starts_on_cancel || actions.iter().any(|action| action.consent))
            .then(|| cx.focus_handle());
        let first = cancel_focus.clone();
        let holds = cx.default_global::<Holds>();
        let opened = Hold::new(&holds.dialogs, &holds.changes);
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            // Kept for as long as the dialog is.
            let _opened = &opened;
            is_over(window, cx);
            let part = if stands.get() {
                1.
            } else {
                way(came, window, cx)
            };
            if part >= 1. {
                stands.set(true);
            }
            let confirm = actions
                .iter()
                .find(|action| action.style == BtnStyle::Primary && !action.consent)
                .filter(|_| !starts_on_cancel)
                .cloned();
            let cancelled = {
                let (on_cancel, close) = (on_cancel.clone(), close.clone());
                move |window: &mut Window, cx: &mut App| {
                    close(window, cx);
                    if let Some(handler) = &on_cancel {
                        handler(window, cx);
                    }
                }
            };
            let footer = div()
                .flex()
                .justify_end()
                .gap(size::CONTROL_GAP)
                .children(aside.clone().map(|aside| {
                    let (close, is_over) = (close.clone(), is_over.clone());
                    let aside_button = button("dialog-aside", aside.label, aside.style).on_click(
                        move |_, window, cx| {
                            if !is_over(window, cx) && (aside.handler)(window, cx) {
                                close(window, cx);
                            }
                        },
                    );
                    div().mr_auto().child(aside_button)
                }))
                .child(
                    button("dialog-cancel", cancel.clone(), cancel_style)
                        .map(|this| match &cancel_focus {
                            Some(focus) => this.track_focus(focus),
                            None => this,
                        })
                        .on_click({
                            let cancelled = cancelled.clone();
                            move |_, window, cx| cancelled(window, cx)
                        }),
                )
                .children(actions.iter().cloned().enumerate().map(|(ix, action)| {
                    let (close, is_over) = (close.clone(), is_over.clone());
                    let press = presses[ix].clone();
                    let action_guarded = action.guard.is_some();
                    let began = press.clone();
                    let (consent, guard) = (action.consent, action.guard.clone());
                    let read = action.clone();
                    let (label, usable) = match &action.state {
                        Some(state) => state(cx),
                        None => (action.label, true),
                    };
                    let answer = button(("dialog-action", ix), label, action.style)
                        .disabled(!usable)
                        .when_some(guard.as_ref(), |this, guard| this.track_focus(&guard.focus))
                        .on_click(move |event, window, cx| {
                            let pressed = began.take();
                            let is_own = |since: Instant| {
                                let with = match event {
                                    // GPUI makes a click of whichever of Enter and
                                    // Space comes up, also of one down from before.
                                    ClickEvent::Keyboard(up) => Press::Key(up.button),
                                    ClickEvent::Mouse(_) if event.click_count() != 1 => {
                                        return false;
                                    }
                                    ClickEvent::Mouse(_) => Press::Mouse,
                                    // A tap begins where it ends.
                                    _ => {
                                        return cx.background_executor().now()
                                            >= since + motion::ARM;
                                    }
                                };
                                pressed.is_some_and(|(by, began)| {
                                    by == with && began >= since + motion::ARM
                                })
                            };
                            let own = match action.consent {
                                true => read.read_since(came, cx).is_some_and(is_own),
                                false => {
                                    let since = guard.as_ref().and_then(|it| it.since.get());
                                    since.is_none_or(is_own)
                                }
                            };
                            // What is dimmed by now is not given, also not by
                            // a press that began before it was.
                            let usable = action.state.as_ref().is_none_or(|state| state(cx).1);
                            if !own || !usable || is_over(window, cx) {
                                return;
                            }
                            if (action.handler)(window, cx) {
                                close(window, cx);
                            }
                        });
                    if consent || action_guarded {
                        watch_press(answer, press).into_any_element()
                    } else {
                        answer.into_any_element()
                    }
                }));
            let (close, is_over) = (close.clone(), is_over.clone());
            let heading = div()
                .id("dialog-title")
                .test_support()
                .role(Role::Heading)
                .aria_label(title.clone())
                .text(text::SERVER_NAME)
                .child(whole_words(title.clone()));
            dialog
                // One that goes would keep what is under it from the mouse until
                // it is gone, so it goes at once: the kit has no way out for one
                // that has no way in.
                .entrance(if part < 1. {
                    DialogEntrance::FadeSlide
                } else {
                    DialogEntrance::None
                })
                // Without the fade, which the kit has for all of it.
                .when(part < 1., |dialog| {
                    dialog.relative().top(size::ARRIVE * (1. - part))
                })
                .title(heading)
                .close_button(false)
                .overlay_closable(false)
                .centered()
                .w(if wide {
                    size::DIALOG_WIDE
                } else {
                    size::DIALOG
                })
                .p(size::DIALOG_PAD)
                .border_0()
                .shadow(Vec::new())
                .rounded(radius::CARD)
                .bg(color::CARD)
                .text(text::BODY)
                .text_color(color::TEXT)
                // `false`: the dialog has closed itself, if it had to.
                .on_ok(move |_, window, cx| {
                    if is_over(window, cx) {
                        return false;
                    }
                    let answered = confirm.as_ref().is_some_and(|action| {
                        let usable = action.state.as_ref().is_none_or(|state| state(cx).1);
                        // It cannot be told here whether the key was down before.
                        let guard = action.guard.as_ref();
                        if let Some(guard) = guard.filter(|guard| guard.since.get().is_some()) {
                            guard.focus.focus(window, cx);
                            return false;
                        }
                        usable && (action.handler)(window, cx)
                    });
                    if answered {
                        close(window, cx);
                    }
                    false
                })
                .on_cancel(move |_, window, cx| {
                    cancelled(window, cx);
                    false
                })
                .when_some(body.clone(), |dialog, body| dialog.child(body(window, cx)))
                .footer(footer)
        });
        own_id.set(Some(id));
        // Focused by us, so the dialog leaves it there.
        if let Some(focus) = first {
            focus.focus(window, cx);
        }
        id
    }
}

// Menu of the right button

actions!(mcsm_menu, [LeaveMenu]);

const MENU_KEYS: &str = "ContextMenu";

/// One entry of a [`context_menu`].
#[derive(Clone)]
pub struct MenuEntry {
    id: &'static str,
    label: SharedString,
    icon: IconName,
    danger: bool,
    description: Option<SharedString>,
    reason: Option<SharedString>,
    live: Option<Reason>,
    on_use: PlainHandler,
}

type Reason = Rc<dyn Fn(&App) -> Option<SharedString>>;

pub fn menu_entry(
    id: &'static str,
    label: impl Into<SharedString>,
    icon: IconName,
    on_use: impl Fn(&mut Window, &mut App) + 'static,
) -> MenuEntry {
    MenuEntry {
        id,
        label: label.into(),
        icon,
        danger: false,
        description: None,
        reason: None,
        live: None,
        on_use: Rc::new(on_use),
    }
}

impl MenuEntry {
    /// For what takes something away.
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    /// What the label does not say, read aloud and not shown. While there is a
    /// [`Self::reason`] that is read instead.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Why it cannot be used now: it is dimmed, and says so under the mouse
    /// and aloud. `None` leaves it usable.
    pub fn reason(mut self, reason: Option<impl Into<SharedString>>) -> Self {
        self.reason = reason.map(Into::into);
        self
    }

    /// A [`MenuEntry::reason`] that is asked for whenever the menu is drawn: whatever it
    /// reads has to draw the window anew when it changes.
    pub fn live_reason(mut self, reason: impl Fn(&App) -> Option<SharedString> + 'static) -> Self {
        self.live = Some(Rc::new(reason));
        self
    }

    fn reason_now(&self, cx: &App) -> Option<SharedString> {
        match &self.live {
            Some(live) => live(cx),
            None => self.reason.clone(),
        }
    }
}

#[must_use = "call `open` to show the menu"]
pub struct ContextMenu {
    name: SharedString,
    /// `None` parts two groups.
    lines: Vec<Option<MenuEntry>>,
}

/// A menu at a place in the window. `name` is read aloud. The arrows move in
/// it, Escape, Tab and a press elsewhere close it, and the focus goes back to
/// where it was before an entry is used.
pub fn context_menu(name: impl Into<SharedString>) -> ContextMenu {
    ContextMenu {
        name: name.into(),
        lines: Vec::new(),
    }
}

impl ContextMenu {
    pub fn entry(mut self, entry: MenuEntry) -> Self {
        self.lines.push(Some(entry));
        self
    }

    pub fn split(mut self) -> Self {
        self.lines.push(None);
        self
    }

    /// Takes the place of what [`open_panel`] or another menu showed.
    pub fn open(self, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let Some(host) = layer_host(window, cx) else {
            return;
        };
        let before = host.update(cx, |host, cx| host.close(window, cx));
        let before = before.or_else(|| window.focused(cx));
        let items: Vec<FocusHandle> = self
            .lines
            .iter()
            .flatten()
            .map(|_| cx.focus_handle())
            .collect();
        let first = self
            .lines
            .iter()
            .flatten()
            .position(|entry| entry.reason_now(cx).is_none())
            .unwrap_or(0);
        if let Some(focus) = items.get(first) {
            focus.focus(window, cx);
        }
        host.update(cx, |host, cx| {
            host.layers += 1;
            host.show(Layer::Menu {
                name: self.name,
                lines: self.lines,
                items,
                at,
                before,
            });
            cx.notify();
        });
        window.refresh();
    }
}

/// Shows `view` at a place in the window, above the page. It stays until
/// [`close_panel`] or a menu, and takes the focus itself.
pub fn open_panel(view: impl Into<AnyView>, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let Some(host) = layer_host(window, cx) else {
        return;
    };
    let view = view.into();
    host.update(cx, |host, cx| {
        host.close(window, cx);
        host.layers += 1;
        host.show(Layer::Panel { view, at });
        cx.notify();
    });
    window.refresh();
}

/// Takes away the panel that shows the view `of`, if it is still there.
pub fn close_panel(of: EntityId, window: &mut Window, cx: &mut App) {
    let Some(host) = layer_host(window, cx) else {
        return;
    };
    host.update(cx, |host, cx| {
        if matches!(&host.open, Some(Layer::Panel { view, .. }) if view.entity_id() == of) {
            host.close(window, cx);
        }
    });
    window.refresh();
}

/// Whether a menu is shown.
pub(crate) fn menu_shown(window: &Window, cx: &App) -> bool {
    layer_host(window, cx)
        .is_some_and(|host| matches!(host.read(cx).open, Some(Layer::Menu { .. })))
}

/// Whether a menu or a panel is shown.
pub fn layer_open(window: &Window, cx: &App) -> bool {
    layer_host(window, cx).is_some_and(|host| host.read(cx).open.is_some())
}

fn layer_host(window: &Window, cx: &App) -> Option<gpui_kit::Entity<LayerHost>> {
    Root::read(window, cx).plugin::<LayerHost>()
}

enum Layer {
    Menu {
        name: SharedString,
        lines: Vec<Option<MenuEntry>>,
        items: Vec<FocusHandle>,
        at: Point<Pixels>,
        /// What had the focus before.
        before: Option<FocusHandle>,
    },
    Panel {
        view: AnyView,
        at: Point<Pixels>,
    },
}

#[derive(Default)]
struct LayerHost {
    open: Option<Layer>,
    /// It has not been drawn yet.
    is_new: bool,
    /// How much of `open` there is.
    seen: TransitionState<f32>,
    /// What was taken away last, while it goes, and how much there is of it.
    going: Option<(Layer, TransitionState<f32>)>,
    /// How many of them have been opened.
    layers: usize,
}

impl LayerHost {
    fn show(&mut self, layer: Layer) {
        // It takes the place of one that is still going.
        self.going = None;
        self.open = Some(layer);
        self.is_new = true;
        self.seen = TransitionState::default();
    }

    /// Takes away what is shown. Gives back where the focus is to go, if it
    /// was in a menu.
    fn close(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<FocusHandle> {
        let mut open = self.open.take()?;
        cx.notify();
        let back = match &mut open {
            Layer::Menu { items, before, .. } => before.take().filter(|_| {
                let focused = window.focused(cx);
                items.iter().any(|item| focused.as_ref() == Some(item))
            }),
            Layer::Panel { .. } => None,
        };
        self.going = (!cx.reduce_motion()).then(|| (open, self.seen.clone()));
        back
    }

    /// Closes the menu and gives the focus back.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(before) = self.close(window, cx) {
            before.focus(window, cx);
        }
        window.refresh();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Layer::Menu { items, .. }) = &self.open else {
            return;
        };
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            self.dismiss(window, cx);
            return;
        }
        if event.keystroke.modifiers.modified() || items.is_empty() {
            return;
        }
        let count = items.len();
        let at = items.iter().position(|item| item.is_focused(window));
        let target = match key {
            "down" => at.map_or(0, |at| (at + 1) % count),
            "up" => at.map_or(count - 1, |at| (at + count - 1) % count),
            "home" => 0,
            "end" => count - 1,
            _ => return,
        };
        cx.stop_propagation();
        items[target].focus(window, cx);
        window.refresh();
    }
}

impl RootPlugin for LayerHost {
    fn has_open_layers(&self, _: &App) -> bool {
        self.open.is_some()
    }
}

impl LayerHost {
    /// A menu, to be used while it is `open`. One that is going has nothing to
    /// press and no place for the focus.
    fn menu(
        &self,
        name: &SharedString,
        lines: &[Option<MenuEntry>],
        items: &[FocusHandle],
        open: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let keyboard = window.last_input_was_keyboard();
        let mut handles = items.iter().filter(|_| open);
        let lines: Vec<AnyElement> = lines
            .iter()
            .map(|line| match line {
                None => div().flex_none().h(size::CONTEXT_SPLIT).into_any_element(),
                Some(entry) => {
                    let focus = handles.next().cloned();
                    let marked = keyboard && focus.as_ref().is_some_and(|f| f.is_focused(window));
                    menu_item(entry.clone(), focus, marked, cx).into_any_element()
                }
            })
            .collect();
        // Each menu has keys of its own: a press that began on an entry of one
        // does nothing on that of another.
        let id = if open {
            ("context-menu", self.layers)
        } else {
            ("context-menu-going", self.layers)
        };
        div()
            .id(id)
            .test_support()
            .role(Role::Menu)
            .aria_label(name.clone())
            .occlude()
            .w(size::CONTEXT_MENU)
            .p(size::CONTEXT_PAD)
            .flex()
            .flex_col()
            .rounded(radius::CONTROL)
            .bg(color::RAISED)
            .text(text::LABEL)
            .text_color(color::TEXT)
            .when(open, |this| {
                this.key_context(MENU_KEYS)
                    // Tab leaves a menu as Escape does: its entries are reached
                    // by the arrows.
                    .on_action(cx.listener(|host, _: &LeaveMenu, window, cx| {
                        host.dismiss(window, cx);
                    }))
                    .capture_key_down(cx.listener(Self::on_key))
                    .on_mouse_down_out(cx.listener(|host, _, window, cx| {
                        host.dismiss(window, cx);
                    }))
            })
            .children(lines)
            .into_any_element()
    }

    /// What `layer` is and where, `part` of the way to its place.
    fn layer(
        &self,
        layer: &Layer,
        open: bool,
        part: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (at, content) = match layer {
            Layer::Panel { view, at } => (*at, view.clone().into_any_element()),
            Layer::Menu {
                name,
                lines,
                items,
                at,
                ..
            } => (*at, self.menu(name, lines, items, open, window, cx)),
        };
        let content = div().risen(part, -size::OPENING).child(content);
        let content = usable(("layer", self.layers), open, content, window, cx);
        deferred(
            anchored()
                .position(at)
                .snap_to_window_with_margin(size::CONTEXT_MARGIN)
                .child(content),
        )
        .with_priority(TOP_PRIORITY - 1)
        .into_any_element()
    }
}

impl Render for LayerHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut layers = Vec::new();
        if let Some((going, seen)) = self.going.take() {
            let part = seen.sample(0., coming(false), window, cx).value;
            if part > 0. {
                layers.push(self.layer(&going, false, part, window, cx));
                self.going = Some((going, seen));
            }
        }
        if let Some(open) = self.open.take() {
            if std::mem::take(&mut self.is_new) {
                self.seen.sample(0., coming(true), window, cx);
            }
            let part = self.seen.sample(1., coming(true), window, cx).value;
            layers.push(self.layer(&open, true, part, window, cx));
            self.open = Some(open);
        }
        div().children(layers)
    }
}

fn menu_item(
    entry: MenuEntry,
    focus: Option<FocusHandle>,
    marked: bool,
    cx: &mut Context<LayerHost>,
) -> Button {
    let reason = entry.reason_now(cx);
    let unusable = reason.is_some();
    let (front, mark) = if entry.danger {
        (color::FAIL, color::FAIL)
    } else {
        (color::TEXT, color::DIM)
    };
    let on_use = entry.on_use;
    Button::new(entry.id)
        .role(Role::MenuItem)
        .accessibility_label(entry.label.clone())
        .disabled(unusable)
        .tab_stop(false)
        .when_some(focus, |this, focus| this.track_focus(&focus))
        .flex_none()
        .w_full()
        .h(size::CONTROL)
        .px(size::CONTEXT_ITEM_PAD)
        .justify_start()
        .gap(size::CONTEXT_ITEM_GAP)
        .rounded(radius::BADGE)
        .text_color(front)
        .when(marked, |this| this.bg(color::OVER))
        .map(|this| {
            if unusable {
                this.opacity(tokens::DISABLED_OPACITY)
            } else {
                this.cursor_pointer().hover(|style| style.bg(color::OVER))
            }
        })
        .when_some(entry.description, |this, said| this.aria_description(said))
        .when_some(reason, |this, reason| {
            let shown = reason.clone();
            this.aria_description(reason)
                .tooltip(move |window, cx| tip(shown.clone(), window, cx))
        })
        .child(icon(entry.icon, size::ICON, mark))
        .child(entry.label)
        .on_click(cx.listener(move |host, _, window, cx| {
            host.dismiss(window, cx);
            // The entry is used with the focus where it was before the menu.
            let on_use = on_use.clone();
            window.defer(cx, move |window, cx| on_use(window, cx));
        }))
}

// Notice

#[derive(Clone)]
#[must_use = "call `show` to show the notice"]
pub struct Toast {
    message: SharedString,
    action: Option<(SharedString, PlainHandler)>,
}

/// One line at the bottom of the window for six seconds.
pub fn toast(message: impl Into<SharedString>) -> Toast {
    Toast {
        message: message.into(),
        action: None,
    }
}

impl Toast {
    /// A button that also closes the notice, such as "되돌리기".
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Rc::new(handler)));
        self
    }

    /// Takes the place of the notice that is there.
    ///
    /// The window has to be opened with `gpui_kit::open_window`, after
    /// [`crate::init`]. That gives it the root that draws the notices. In a
    /// window opened before `init` nothing is shown, without an error.
    ///
    /// # Panics
    ///
    /// If the window was opened in another way, such as `App::open_window`
    /// without a `Root`.
    pub fn show(self, window: &mut Window, cx: &mut App) {
        self.show_numbered(window, cx);
    }

    /// The same, and gives what to take the notice back by, with
    /// [`close_toast`].
    pub fn show_numbered(self, window: &mut Window, cx: &mut App) -> Option<ToastId> {
        let host = Root::read(window, cx).plugin::<ToastHost>()?;
        let offers = self.action.is_some().then(|| unfinished(cx));
        Some(host.update(cx, |host, cx| {
            host.shown += 1;
            host.offers = offers;
            host.toast = Some(self);
            // Replacing the task stops the time of the notice before.
            host.hide = Some(cx.spawn(async move |host, cx| {
                cx.background_executor().timer(motion::TOAST).await;
                _ = host.update(cx, |host, cx| host.close(cx));
            }));
            cx.notify();
            ToastId(host.shown)
        }))
    }
}

/// Which notice, of all that were shown in a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastId(u64);

/// While a notice is at the bottom of the window, what a page leaves free there
/// so that nothing lies under it: more for one of several lines, as high as it
/// was last laid out.
pub fn toast_room(window: &Window, cx: &App) -> Option<Pixels> {
    let host = Root::read(window, cx).plugin::<ToastHost>()?;
    let host = host.read(cx);
    host.toast.as_ref()?;
    Some(size::TOAST_ROOM + (host.height - size::TOAST_LINE).max(Pixels::ZERO))
}

/// Whether a notice with a button is shown, which would be lost with it.
pub fn toast_offers(window: &Window, cx: &App) -> bool {
    let host = Root::read(window, cx).plugin::<ToastHost>();
    let toast = host.and_then(|host| host.read(cx).toast.as_ref());
    toast.is_some_and(|toast| toast.action.is_some())
}

/// Takes the notice `id` away, if it is still the one that is shown.
pub fn close_toast(id: ToastId, window: &mut Window, cx: &mut App) {
    let Some(host) = Root::read(window, cx).plugin::<ToastHost>() else {
        return;
    };
    host.update(cx, |host, cx| {
        if host.shown == id.0 {
            host.hide = None;
            host.close(cx);
        }
    });
}

#[derive(Default)]
struct ToastHost {
    toast: Option<Toast>,
    /// The one that was drawn last, which is what is seen going.
    last: Option<Toast>,
    seen: TransitionState<f32>,
    /// How many notices were shown.
    shown: u64,
    /// How high the notice was laid out last.
    height: Pixels,
    hide: Option<Task<()>>,
    /// While the notice has a button.
    offers: Option<Hold>,
}

impl ToastHost {
    fn close(&mut self, cx: &mut Context<Self>) {
        self.toast = None;
        self.offers = None;
        cx.notify();
    }
}

impl RootPlugin for ToastHost {
    fn has_open_layers(&self, _: &App) -> bool {
        self.toast.is_some()
    }
}

impl Render for ToastHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let there = self.toast.is_some();
        let target = if there { 1. } else { 0. };
        let part = self.seen.sample(target, coming(there), window, cx).value;
        if there || part <= 0. {
            self.last = self.toast.clone();
        }
        let Some(Toast { message, action }) = self.last.clone() else {
            // Also where it goes at once, without animations: a focus in it goes
            // back to what had it.
            return usable("notice", false, gpui_kit::Empty, window, cx).into_any_element();
        };
        let has_action = action.is_some();
        let action = action.map(|(label, handler)| -> Btn {
            button("toast-action", label, BtnStyle::Secondary)
                .small()
                .on_raised()
                .on_click(cx.listener(move |host, _: &ClickEvent, window, cx| {
                    host.hide = None;
                    host.close(cx);
                    handler(window, cx);
                }))
        });
        let host = cx.entity();
        let notice = div()
            .id("toast")
            .test_support()
            .role(Role::Status)
            .aria_label(message.clone())
            .occlude()
            .max_w_full()
            .min_h(size::CONTROL)
            .flex()
            .items_center()
            .gap(size::TOAST_GAP)
            .py(size::TOAST_PAD_Y)
            .pl(size::TOAST_PAD_X)
            .pr(if has_action {
                size::TOAST_PAD_Y
            } else {
                size::TOAST_PAD_X
            })
            .rounded(radius::CONTROL)
            .bg(color::RAISED)
            .text(text::BODY)
            .text_color(color::TEXT)
            .child(div().min_w_0().child(whole_words(message)))
            .children(action)
            // What makes room for it has to know how high it is.
            .on_prepaint(move |bounds, window, cx| {
                let height = bounds.size.height;
                if host.read(cx).height == height {
                    return;
                }
                let host = host.clone();
                window.defer(cx, move |_, cx| {
                    host.update(cx, |host, cx| {
                        host.height = height;
                        cx.notify();
                    });
                });
            })
            .risen(part, size::ARRIVE);
        let notice = usable("notice", there, notice, window, cx);
        deferred(
            div()
                .absolute()
                .bottom(size::TOAST_BOTTOM)
                .left_0()
                .right_0()
                .px(size::TOAST_PAD_X)
                .flex()
                .justify_center()
                .child(notice),
        )
        .with_priority(TOP_PRIORITY)
        .into_any_element()
    }
}
