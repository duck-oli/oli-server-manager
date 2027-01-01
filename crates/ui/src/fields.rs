use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Bounds, ElementId, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, RenderOnce,
    Rgba, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    TestSupportExt as _, Window,
    base::{Button, ElementExt as _, NumberInput, Popover},
    component::input::Input,
    div,
    prelude::FluentBuilder as _,
};

pub use gpui_kit::component::input::{InputEvent, InputState};

use crate::{
    controls::{
        SelectHandler, expandable, focus_mark, icon_button, keyed_focus, with_raised_scrollbar,
    },
    icons::{IconName, icon},
    motion::{passing, reveal},
    tokens::{self, StyledText as _, TextStyle, color, radius, size, text},
};

/// What a field lies on. Its own color is the other one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Card,
    Main,
}

impl Surface {
    fn field(self) -> Rgba {
        match self {
            Self::Card => color::MAIN,
            Self::Main => color::CARD,
        }
    }

    /// The frame of choices side by side: as a field, so that it is seen.
    pub(crate) fn ground_of_choices(self) -> Rgba {
        self.field()
    }
}

/// A text field or a number field.
#[derive(IntoElement)]
pub struct Field {
    state: Entity<InputState>,
    name: SharedString,
    surface: Surface,
    number: bool,
    icon: Option<IconName>,
    style: TextStyle,
    invalid: Option<SharedString>,
    disabled: bool,
    read_only: bool,
    /// A search field without the cross of its own.
    no_cross: bool,
    /// The width of a short field, and whether it stands at the right end.
    short: Option<(Pixels, bool)>,
}

fn field(
    state: &Entity<InputState>,
    name: impl Into<SharedString>,
    on: Surface,
    number: bool,
) -> Field {
    Field {
        state: state.clone(),
        name: name.into(),
        surface: on,
        number,
        icon: None,
        style: text::BODY,
        invalid: None,
        disabled: false,
        read_only: false,
        no_cross: false,
        short: None,
    }
}

/// `name` is read aloud. The placeholder belongs to `state`.
pub fn text_input(state: &Entity<InputState>, name: impl Into<SharedString>, on: Surface) -> Field {
    field(state, name, on, false)
}

/// A field that takes only numbers; the up and down keys change it by the
/// step of `state`.
pub fn number_input(
    state: &Entity<InputState>,
    name: impl Into<SharedString>,
    on: Surface,
) -> Field {
    field(state, name, on, true)
}

impl Field {
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// For a search field beside which a button closes the search.
    pub fn no_cross(mut self) -> Self {
        self.no_cross = true;
        self
    }

    /// For commands, addresses and JVM options.
    pub fn mono(mut self) -> Self {
        self.style = text::CONSOLE;
        self
    }

    /// Marks the value as wrong and says why and what would be right.
    pub fn invalid(mut self, reason: impl Into<SharedString>) -> Self {
        self.invalid = Some(reason.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// For a number such as a port: the field is short, what is wrong with it
    /// still takes the room there is.
    pub fn narrow(mut self) -> Self {
        self.short = Some((size::NUMBER_FIELD, false));
        self
    }

    /// The same, as wide as `width` and at the right end of the room.
    pub fn short_at_end(mut self, width: Pixels) -> Self {
        self.short = Some((width, true));
        self
    }

    /// Looks and takes the focus as ever, but takes no change from the user. Of
    /// a text field.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focused = self.state.focus_handle(cx).is_focused(window);
        let background = if self.invalid.is_some() {
            color::FAIL_BG
        } else if focused {
            color::FIELD_FOCUS
        } else {
            self.surface.field()
        };
        // A search that has words in it can be taken back in one press.
        let cross = (self.icon == Some(IconName::Search)
            && !self.no_cross
            && !self.disabled
            && !self.read_only
            && !self.state.read(cx).value().is_empty())
        .then(|| {
            let state = self.state.clone();
            icon_button("clear-search", IconName::X, "검색어 지우기")
                .small()
                .on_click(move |_, window, cx| {
                    state.update(cx, |input, cx| {
                        // As typing does, so that who filters hears of it.
                        input.clean(window, cx);
                        input.focus(window, cx);
                    });
                })
        });
        let input = Input::new(&self.state)
            .bordered(false)
            .focus_bordered(false)
            .disabled(self.disabled)
            .readonly(self.read_only)
            .when_some(self.icon, |this, name| {
                this.prefix(icon(name, size::ICON, color::DIM))
            })
            .when_some(cross, |this, cross| this.suffix(cross))
            .bg(background)
            .rounded(radius::CONTROL)
            .px(size::FIELD_PAD)
            .gap(size::CONTROL_GAP)
            .text(self.style)
            .text_color(color::TEXT);
        // `Input` has a method of the same name that is only for many lines.
        let input = Styled::h(input, size::CONTROL);
        let control = if self.number {
            NumberInput::new(&self.state)
                .stepper(false)
                .disabled(self.disabled)
                .accessibility_label(self.name.clone())
                .w_full()
                .input(input)
                .into_any_element()
        } else {
            input.aria_label(self.name.clone()).into_any_element()
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(size::FIELD_ERROR_GAP)
            .child(match self.short {
                Some((width, at_end)) => div()
                    .w(width)
                    .when(at_end, |this| this.ml_auto())
                    .child(control)
                    .into_any_element(),
                None => control,
            })
            .child(
                reveal(
                    ("input-wrong", self.state.entity_id()),
                    self.invalid,
                    |reason, _, _| {
                        div()
                            .id("input-error")
                            .test_support()
                            .role(Role::Alert)
                            .aria_label(reason.clone())
                            .text(text::CAPTION)
                            .text_color(color::FAIL)
                            .child(reason)
                    },
                )
                .gap(size::FIELD_ERROR_GAP),
            )
    }
}

/// One of a list that opens below the field.
#[derive(IntoElement)]
pub struct Choice {
    id: ElementId,
    name: SharedString,
    options: Vec<SharedString>,
    selected: Option<usize>,
    surface: Surface,
    placeholder: SharedString,
    disabled: bool,
    focus: Option<FocusHandle>,
    on_select: Option<SelectHandler>,
}

/// `name` is read aloud. `gpui-kit` has a select box too, but its list always
/// has a line and a shadow around it, which `DESIGN.md` forbids.
pub fn select<T: Clone + Into<SharedString>>(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    options: &[T],
    selected: Option<usize>,
    on: Surface,
) -> Choice {
    Choice {
        id: id.into(),
        name: name.into(),
        options: options.iter().cloned().map(Into::into).collect(),
        selected,
        surface: on,
        placeholder: "고르기".into(),
        disabled: false,
        focus: None,
        on_select: None,
    }
}

impl Choice {
    /// Shown while nothing is chosen.
    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Lets the caller move the focus to the box.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

struct Menu {
    open: bool,
    /// The option that Enter would choose.
    cursor: usize,
    scroll: ScrollHandle,
    /// Of the closed field, whose width the list takes.
    field: Bounds<Pixels>,
}

impl Menu {
    fn open(&mut self, at: usize) {
        self.open = true;
        self.move_to(at);
    }

    fn move_to(&mut self, at: usize) {
        self.cursor = at;
        self.scroll.scroll_to_item(at);
    }
}

impl RenderOnce for Choice {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&self.id, window, cx));
        let menu = window.use_keyed_state((self.id.clone(), "menu"), cx, |_, _| Menu {
            open: false,
            cursor: 0,
            scroll: ScrollHandle::new(),
            field: Bounds::default(),
        });
        let count = self.options.len();
        let start = self.selected.filter(|ix| *ix < count).unwrap_or(0);
        let usable = !self.disabled && count > 0;
        let open = menu.read(cx).open && usable;

        let chosen = self.selected.and_then(|ix| self.options.get(ix)).cloned();
        let field = Button::new(self.id.clone())
            .track_focus(&focus)
            .role(Role::ComboBox)
            .accessibility_label(self.name.clone())
            .aria_value(chosen.clone().unwrap_or_else(|| self.placeholder.clone()))
            .map(|this| {
                if !usable {
                    return this.aria_expanded(open);
                }
                let menu = menu.clone();
                expandable(this, open, move |_, cx| {
                    menu.update(cx, |menu, _| {
                        if open {
                            menu.open = false;
                        } else {
                            menu.open(start);
                        }
                    });
                })
            })
            .disabled(self.disabled)
            .relative()
            .w_full()
            .h(size::CONTROL)
            .px(size::FIELD_PAD)
            .gap(size::CONTROL_GAP)
            .rounded(radius::CONTROL)
            .bg(if open || focus.is_focused(window) {
                color::FIELD_FOCUS
            } else {
                self.surface.field()
            })
            .text(text::BODY)
            .text_color(if chosen.is_some() {
                color::TEXT
            } else {
                color::FAINT
            })
            .map(|this| {
                if self.disabled {
                    this.opacity(tokens::DISABLED_OPACITY)
                } else {
                    this.cursor_pointer()
                }
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(chosen.unwrap_or(self.placeholder)),
            )
            .child(icon(IconName::ChevronDown, size::ICON, color::DIM))
            .children(focus_mark(&focus, radius::CONTROL, window));

        let choose: SelectHandler = {
            let menu = menu.clone();
            let on_select = self.on_select;
            Rc::new(move |ix, window, cx| {
                menu.update(cx, |menu, cx| {
                    menu.open = false;
                    cx.notify();
                });
                window.refresh();
                if let Some(handler) = &on_select {
                    handler(ix, window, cx);
                }
            })
        };

        let list = {
            let (menu, choose, options) = (menu.clone(), choose.clone(), self.options);
            let name = self.name;
            let selected = self.selected;
            move |_: &mut Window, cx: &mut App| -> AnyElement {
                let state = menu.read(cx);
                let cursor = state.cursor.min(count.saturating_sub(1));
                let rows = options.into_iter().enumerate().map(|(ix, option)| {
                    let (menu, choose) = (menu.clone(), choose.clone());
                    div()
                        .id(("select-option", ix))
                        .test_support()
                        .role(Role::ListBoxOption)
                        .aria_label(option.clone())
                        .aria_selected(selected == Some(ix))
                        .aria_position_in_set(ix + 1)
                        .aria_size_of_set(count)
                        // The popup has the focus; this is what is read.
                        .when(ix == cursor, |this| this.aria_active_descendant())
                        .flex_none()
                        .h(size::MENU_ITEM)
                        .px(size::MENU_ITEM_PAD)
                        .flex()
                        .items_center()
                        .gap(size::CONTROL_GAP)
                        .rounded(radius::BADGE)
                        .cursor_pointer()
                        .when(ix == cursor, |this| this.bg(color::OVER))
                        .child(div().flex_1().min_w_0().truncate().child(option))
                        .when(selected == Some(ix), |this| {
                            this.child(icon(IconName::Check, size::ICON, color::TEXT))
                        })
                        // Without scrolling: the row is under the mouse already.
                        .on_mouse_move(move |_, window, cx| {
                            menu.update(cx, |menu, _| {
                                if menu.cursor != ix {
                                    menu.cursor = ix;
                                    window.refresh();
                                }
                            });
                        })
                        .on_click(move |_, window, cx| choose(ix, window, cx))
                });
                // A bar has its room beside the rows; a list that is seen whole keeps
                // none for it.
                let high = size::MENU_ITEM * count as f32 + size::MENU_PAD * 2.;
                let is_cut = high > size::MENU_MAX;
                let list = div()
                    .id("select-list")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(name)
                    .w(state.field.size.width)
                    .max_h(size::MENU_MAX)
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll)
                    .flex()
                    .flex_col()
                    .p(size::MENU_PAD)
                    .when(is_cut, |this| this.pr(size::BAR_ROOM))
                    .rounded(radius::CONTROL)
                    .bg(color::RAISED)
                    .text(text::BODY)
                    .text_color(color::TEXT)
                    .children(rows);
                match is_cut {
                    true => {
                        with_raised_scrollbar(list, "select-bar", &state.scroll, size::MENU_PAD)
                            .into_any_element()
                    }
                    false => list.into_any_element(),
                }
            }
        };
        let passing = passing(
            (self.id.clone(), "list"),
            -size::OPENING,
            Box::new(list),
            window,
            cx,
        );
        let around = passing.clone();

        div()
            .w_full()
            .on_prepaint({
                let menu = menu.clone();
                move |bounds, _, cx| menu.update(cx, |menu, _| menu.field = bounds)
            })
            // The list is a descendant of this element, so its keys pass here
            // first.
            .when(usable, |this| {
                let menu = menu.clone();
                this.capture_key_down(move |event: &KeyDownEvent, window, cx| {
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    let key = event.keystroke.key.as_str();
                    let last = count - 1;
                    let (open, cursor) = {
                        let menu = menu.read(cx);
                        (menu.open, menu.cursor.min(last))
                    };
                    let target = match (open, key) {
                        (false, "up" | "down") => start,
                        (true, "down") => (cursor + 1).min(last),
                        (true, "up") => cursor.saturating_sub(1),
                        (true, "home") => 0,
                        (true, "end") => last,
                        (true, "enter" | "space") => {
                            cx.stop_propagation();
                            choose(cursor, window, cx);
                            return;
                        }
                        _ => return,
                    };
                    cx.stop_propagation();
                    menu.update(cx, |menu, _| menu.open(target));
                    window.refresh();
                })
            })
            .child(
                Popover::new((self.id, "popover"))
                    .w_full()
                    .offset(size::MENU_PAD)
                    .open(open)
                    .trigger_with(move |_, _, _| around.around(field).into_any_element())
                    .on_open_change(move |open, window, cx| {
                        menu.update(cx, |menu, _| {
                            if *open && usable {
                                menu.open(start);
                            } else {
                                menu.open = false;
                            }
                        });
                        window.refresh();
                    })
                    .content(move |_, window, cx| passing.open(window, cx)),
            )
    }
}
