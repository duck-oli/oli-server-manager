//! What appears above the screen: popups, dialogs and notices.

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui_kit::{
    Anchor, AnyElement, App, ClickEvent, Context, ElementId, InteractiveElement as _, IntoElement,
    KeyboardButton, MouseButton, ParentElement as _, Pixels, Render, RenderOnce, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window,
    base::{Popover, Root, RootPlugin, Selectable, TOP_PRIORITY},
    component::{WindowExt as _, dialog::DialogId},
    deferred, div,
    prelude::FluentBuilder as _,
};

use crate::{
    controls::{Btn, BtnStyle, SwitchHandler, button},
    tokens::{StyledText as _, color, motion, radius, size, text},
};

pub(crate) fn init(cx: &mut App) {
    Root::register_plugin::<ToastHost>(cx, |_, _| ToastHost::default());
}

/// What a press that may answer with consent was made with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Press {
    /// The key that went down, which has to be the one that comes up.
    Key(KeyboardButton),
    Mouse,
}

/// Notes in `press` how a press on `button` began, if it did so on the button
/// and the dialog, which `came` then, had been there long enough to be seen.
fn watch_press(button: Btn, press: Rc<Cell<Option<Press>>>, came: Instant) -> impl IntoElement {
    let seen = move |cx: &App| cx.background_executor().now() - came >= motion::ARM;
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
                Some(with) => key.set(seen(cx).then_some(Press::Key(with))),
            }
        })
        // After the button has answered to it.
        .on_key_up(move |_, _, _| up.set(None))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            mouse.set(seen(cx).then_some(Press::Mouse));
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

impl<T: Selectable + IntoElement + 'static> RenderOnce for Popup<T> {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let (content, width, menu) = (self.content, self.width, self.menu);
        Popover::new(self.id)
            .anchor(self.anchor)
            .offset(size::POPUP_GAP)
            .when_some(self.open, |this, open| this.open(open))
            .when_some(self.on_open_change, |this, handler| {
                this.on_open_change(move |open, window, cx| handler(*open, window, cx))
            })
            .trigger(self.trigger)
            .content(move |_, window, cx| {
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
            })
    }
}

// Dialog

type PlainHandler = Rc<dyn Fn(&mut Window, &mut App)>;
type Body = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;
type ActionHandler = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

#[derive(Clone)]
struct Action {
    label: SharedString,
    style: BtnStyle,
    handler: ActionHandler,
    /// Only a press of its own button, once the dialog had time to be seen.
    consent: bool,
    /// Not triggered by a stray Enter outside its own button; initial focus
    /// starts on cancel.
    careful: bool,
}

#[must_use = "call `open` to show the dialog"]
pub struct Dialog {
    title: SharedString,
    body: Option<Body>,
    cancel: SharedString,
    actions: Vec<Action>,
    on_cancel: Option<PlainHandler>,
    wide: bool,
}

/// A question in front of the darkened window. Escape and the cancel button
/// close it without doing anything.
pub fn dialog(title: impl Into<SharedString>) -> Dialog {
    Dialog {
        title: title.into(),
        body: None,
        cancel: "취소".into(),
        actions: Vec::new(),
        on_cancel: None,
        wide: false,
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
                .child(text.clone())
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

    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel = label.into();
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
    /// a text field gives the first primary answer.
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
            careful: false,
        });
        self
    }

    /// Adds an answer that only fires when its own button is activated, never
    /// from Enter pressed elsewhere in the dialog. Focus starts on cancel.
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
            consent: false,
            careful: true,
        });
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
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.actions.push(Action {
            label: label.into(),
            style: BtnStyle::Primary,
            handler: Rc::new(move |window, cx| {
                handler(window, cx);
                true
            }),
            consent: true,
            careful: false,
        });
        self
    }

    /// Gives the id to close it by, for when what it asks about is over.
    pub fn open(self, window: &mut Window, cx: &mut App) -> DialogId {
        let Self {
            title,
            body,
            cancel,
            actions,
            on_cancel,
            wide,
        } = self;
        // An answer may open the next dialog, so each one closes itself and
        // not whichever is on top.
        let own_id = Rc::new(Cell::new(None));
        let close = {
            let own_id = own_id.clone();
            move |window: &mut Window, cx: &mut App| {
                if let Some(id) = own_id.get() {
                    window.close_dialog_by_id(id, cx);
                }
            }
        };
        let came = cx.background_executor().now();
        // The press on the consent button that has not been let go yet.
        let press = Rc::new(Cell::new(None));
        let cancel_focus = actions
            .iter()
            .any(|action| action.consent || action.careful)
            .then(|| cx.focus_handle());
        let first = cancel_focus.clone();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let confirm = actions
                .iter()
                .find(|action| {
                    action.style == BtnStyle::Primary && !action.consent && !action.careful
                })
                .map(|action| action.handler.clone());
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
                .child(
                    button("dialog-cancel", cancel.clone(), BtnStyle::Secondary)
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
                    let close = close.clone();
                    let began = press.clone();
                    let consent = action.consent;
                    let answer = button(("dialog-action", ix), action.label, action.style)
                        .on_click(move |event, window, cx| {
                            let pressed = began.take();
                            let own = match event {
                                // GPUI makes a click of whichever of Enter and
                                // Space comes up, also of one down from before.
                                ClickEvent::Keyboard(up) => pressed == Some(Press::Key(up.button)),
                                ClickEvent::Mouse(_) => {
                                    pressed == Some(Press::Mouse) && event.click_count() == 1
                                }
                                // A tap begins where it ends.
                                _ => cx.background_executor().now() - came >= motion::ARM,
                            };
                            if action.consent && !own {
                                return;
                            }
                            if (action.handler)(window, cx) {
                                close(window, cx);
                            }
                        });
                    if consent {
                        watch_press(answer, press.clone(), came).into_any_element()
                    } else {
                        answer.into_any_element()
                    }
                }));
            let close = close.clone();
            let heading = div()
                .id("dialog-title")
                .test_support()
                .role(Role::Heading)
                .aria_label(title.clone())
                .text(text::SERVER_NAME)
                .child(title.clone());
            dialog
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
                    if confirm.as_ref().is_some_and(|confirm| confirm(window, cx)) {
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
        Some(host.update(cx, |host, cx| {
            host.shown += 1;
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
    /// How many notices were shown.
    shown: u64,
    hide: Option<Task<()>>,
}

impl ToastHost {
    fn close(&mut self, cx: &mut Context<Self>) {
        self.toast = None;
        cx.notify();
    }
}

impl RootPlugin for ToastHost {
    fn has_open_layers(&self, _: &App) -> bool {
        self.toast.is_some()
    }
}

impl Render for ToastHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(Toast { message, action }) = self.toast.clone() else {
            return div().into_any_element();
        };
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
            .pr(if action.is_some() {
                size::TOAST_PAD_Y
            } else {
                size::TOAST_PAD_X
            })
            .rounded(radius::CONTROL)
            .bg(color::RAISED)
            .text(text::BODY)
            .text_color(color::TEXT)
            .child(div().min_w_0().child(message))
            .children(action);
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
