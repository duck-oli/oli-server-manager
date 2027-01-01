//! The field a name is changed in, in its own row or beside a tile.

use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    Styled as _, Subscription, Window, div, point,
};

use mcsm_core::layout::{LayoutChange, check_change};

use crate::{
    fields::{InputEvent, InputState, Surface, text_input},
    menu::{MenuAt, asks_for_menu},
    overlay::{Hold, close_panel, open_panel, unfinished},
    tokens::{color, radius, size},
};

/// The longest a name can be.
pub const NAME_MAX: usize = 64;

/// What is wrong with this name of a server.
pub fn wrong_name(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some("이름을 적어 주세요")
    } else if name.trim().chars().count() > NAME_MAX {
        Some("이름은 64자까지 적을 수 있습니다")
    } else {
        None
    }
}

/// What is wrong with this name of a folder: all that is refused where the order is kept.
pub fn wrong_folder_name(name: &str) -> Option<&'static str> {
    wrong_name(name).or_else(|| {
        let change = LayoutChange::Rename {
            group: String::new(),
            name: name.to_string(),
        };
        let refused = check_change(&change).is_err();
        refused.then_some("줄 바꿈 없이 64자까지 적어 주세요")
    })
}

type Writes = Rc<dyn Fn(String, &mut App)>;

/// The name that is changed.
pub struct NameOf {
    /// What the field is called.
    pub label: &'static str,
    pub was: String,
    /// What is wrong with a name, if anything is.
    pub wrong: fn(&str) -> Option<&'static str>,
    /// Whether it can be changed still.
    pub stands: Rc<dyn Fn(&App) -> bool>,
    pub write: Writes,
}

/// The field is done with: it is to be taken away.
pub struct Ended;

/// The field both places change a name in. Enter and leaving it save, Escape
/// does not. It saves nothing once the name does not stand any more.
pub struct NameField {
    of: NameOf,
    input: Entity<InputState>,
    wrong: Option<&'static str>,
    done: bool,
    /// Beside a tile, with a box of its own.
    boxed: bool,
    /// What had the focus before.
    before: Option<FocusHandle>,
    /// Until it is done.
    unfinished: Option<Hold>,
    _heard: [Subscription; 2],
}

impl EventEmitter<Ended> for NameField {}

/// A field for the name of `of`, which has the focus and all of it chosen. It ends once
/// `watched` changes so that the name does not stand any more.
pub fn name_field<M: 'static>(
    of: NameOf,
    watched: &Entity<M>,
    boxed: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<NameField> {
    let before = window.focused(cx);
    let field = cx.new(|cx| {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(of.was.clone()));
        let heard = cx.subscribe_in(&input, window, NameField::heard);
        let watched = cx.observe_in(watched, window, |field: &mut NameField, _, window, cx| {
            if !(field.of.stands)(cx) {
                field.end(window, cx);
            }
        });
        NameField {
            of,
            input,
            wrong: None,
            done: false,
            boxed,
            before,
            unfinished: Some(unfinished(cx)),
            _heard: [heard, watched],
        }
    });
    let input = field.read(cx).input.clone();
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    field
}

/// Opens such a field beside the tile a menu was of.
pub fn name_beside<M: 'static>(
    of: NameOf,
    watched: &Entity<M>,
    at: MenuAt,
    window: &mut Window,
    cx: &mut App,
) {
    let field = name_field(of, watched, true, window, cx);
    window
        .subscribe(&field, cx, |field, _: &Ended, window, cx| {
            close_panel(field.entity_id(), window, cx);
        })
        .detach();
    let at = point(at.of.right() + size::BESIDE_GAP, at.of.top());
    open_panel(field, at, window, cx);
}

impl NameField {
    fn heard(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => self.save(false, window, cx),
            // Another window that comes to the front leaves the focus here.
            InputEvent::Blur if !input.focus_handle(cx).is_focused(window) => {
                self.save(true, window, cx);
            }
            InputEvent::Change => {
                if self.wrong.take().is_some() {
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// Saves what is typed, if it is a name and another one. `left`: the user
    /// went elsewhere, so nothing is asked of them again.
    fn save(&mut self, left: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.done {
            return;
        }
        if !(self.of.stands)(cx) {
            self.end(window, cx);
            return;
        }
        let name = self.input.read(cx).value().trim().to_string();
        if let Some(wrong) = (self.of.wrong)(&name) {
            if left {
                self.end(window, cx);
            } else {
                self.wrong = Some(wrong);
                cx.notify();
            }
            return;
        }
        if name != self.of.was {
            let write = self.of.write.clone();
            write(name, cx);
        }
        self.end(window, cx);
    }

    fn end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        self.unfinished = None;
        // Where the focus was, unless the user has taken it elsewhere.
        if self.input.focus_handle(cx).is_focused(window)
            && let Some(before) = &self.before
        {
            before.focus(window, cx);
        }
        cx.emit(Ended);
        cx.notify();
    }
}

impl Render for NameField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = text_input(&self.input, self.of.label, Surface::Card);
        let field = match self.wrong {
            Some(wrong) => field.invalid(wrong),
            None => field,
        };
        let body = div()
            .w_full()
            .capture_key_down(cx.listener(|field, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    field.end(window, cx);
                }
            }))
            // The menu of the row it is in would take the focus, which saves.
            .on_key_down(|event, _, cx| {
                if asks_for_menu(event) {
                    cx.stop_propagation();
                }
            })
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // A press on what takes no focus is leaving the field as well.
            .on_mouse_down_out(cx.listener(|field, _, window, cx| {
                if field.input.focus_handle(cx).is_focused(window) {
                    field.save(true, window, cx);
                }
            }))
            .child(field);
        if !self.boxed {
            return body.into_any_element();
        }
        div()
            .occlude()
            .w(size::CONTEXT_MENU)
            .p(size::CONTEXT_PAD)
            .rounded(radius::CONTROL)
            .bg(color::RAISED)
            .child(body)
            .into_any_element()
    }
}
