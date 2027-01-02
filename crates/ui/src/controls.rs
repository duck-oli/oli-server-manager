use std::rc::Rc;

use gpui_kit::{
    AccessibleAction, AnyElement, AnyView, App, ClickEvent, Div, ElementId, Entity, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, Orientation, ParentElement, Pixels, RenderOnce,
    Rgba, Role, ScrollHandle, SharedString, Size, StatefulInteractiveElement, StyleRefinement,
    Styled, TestSupportExt as _, Toggled, Window,
    base::{
        Button, Checkbox, CheckboxState, Selectable, Slider, SliderIndicator, SliderThumb,
        SliderTrack, Switch, TestTextExt as _, Transition, transition,
    },
    canvas,
    component::{
        scroll::{Scrollbar, ScrollbarAxis, ScrollbarHandle},
        tooltip::Tooltip,
    },
    div, point,
    prelude::FluentBuilder as _,
    px, relative,
};

pub use gpui_kit::component::slider::{SliderEvent, SliderState, SliderValue};

use crate::{
    fields::Surface,
    icons::{IconName, icon},
    motion::{Glide, Rise as _, glide, mix, slowing, turn},
    ring::turning,
    tips::{Tip, tipped},
    tokens::{
        self, StyledText as _, TextStyle, color, motion, radius,
        size::{self, FOCUS_GAP, FOCUS_LINE},
        text,
    },
    words::whole_words,
};

pub(crate) type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
pub(crate) type SwitchHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub(crate) type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Group of a control whose icon changes with the control under the mouse. What changes
/// needs an id, also for [`InteractiveElement::hover`]: only then GPUI draws it again as
/// the mouse comes and goes.
pub(crate) const HOVER: &str = "control";

/// For a choice, which has a look of its own under the mouse only while it is
/// not the `chosen` one. Do not give it [`InteractiveElement::hover`] only then:
/// GPUI notes whether the mouse is on an element only while the element has a
/// hover style, and takes the colour of words from that note. A style that is
/// taken away and given again finds the note as it was before, so the words stay
/// bright until the mouse moves. So this gives one always, which does nothing
/// while chosen.
pub trait HoverUnless: InteractiveElement + Sized {
    fn hover_unless(
        self,
        chosen: bool,
        style: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        self.hover(|plain| if chosen { plain } else { style(plain) })
    }
}

impl<E: InteractiveElement> HoverUnless for E {}

/// The focus handle of the control `id`, the same from frame to frame.
pub fn keyed_focus(id: &ElementId, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state((id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone()
}

/// The line around a control that the keyboard reached. The control has to be
/// `relative`, and nothing that scrolls may cut within [`FOCUS_LINE`] and
/// [`FOCUS_GAP`] of it.
///
/// [`FOCUS_LINE`]: crate::tokens::size::FOCUS_LINE
/// [`FOCUS_GAP`]: crate::tokens::size::FOCUS_GAP
pub fn focus_mark(focus: &FocusHandle, radius: Pixels, window: &Window) -> Option<Div> {
    let outside = FOCUS_LINE + FOCUS_GAP;
    (focus.is_focused(window) && window.last_input_was_keyboard()).then(|| {
        div()
            .absolute()
            .top(-outside)
            .right(-outside)
            .bottom(-outside)
            .left(-outside)
            .rounded(radius + outside)
            .border(FOCUS_LINE)
            .border_color(color::BAR)
    })
}

/// [`focus_mark`] painted within the control instead of around it, for one
/// that lies against another, or against the edge of what cuts it off.
/// `radius` is that of the control.
pub fn focus_mark_within(focus: &FocusHandle, radius: Pixels, window: &Window) -> Option<Div> {
    let inside = FOCUS_LINE + FOCUS_GAP;
    focus_mark(focus, radius - inside, window).map(|mark| {
        div()
            .absolute()
            .top(inside)
            .right(inside)
            .bottom(inside)
            .left(inside)
            .child(mark)
    })
}

/// What a tooltip looks like, for a text that may be cut off.
pub fn tip(name: SharedString, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, _| {
        div()
            .id("tip")
            .test_support()
            .child(whole_words(name.clone()))
    })
    .border_0()
    .shadow(Vec::new())
    .rounded(radius::BADGE)
    .bg(color::RAISED)
    .text_color(color::TEXT)
    .px(size::TOOLTIP_PAD_X)
    .py(size::TOOLTIP_PAD_Y)
    .text(text::CAPTION)
    .build(window, cx)
}

/// Says whether `control` is open, and has `activate` open and close it for
/// assistive technology. Windows then offers Expand and Collapse instead of the
/// press of a button, and GPUI does nothing for them by itself.
pub(crate) fn expandable<E: StatefulInteractiveElement>(
    control: E,
    open: bool,
    activate: impl Fn(&mut Window, &mut App) + 'static,
) -> E {
    let (change, unchanged) = if open {
        (AccessibleAction::Collapse, AccessibleAction::Expand)
    } else {
        (AccessibleAction::Expand, AccessibleAction::Collapse)
    };
    // Only once until the next frame, which says how it is by then.
    let mut activate = Some(activate);
    control
        .aria_expanded(open)
        .on_a11y_action(change, move |_, window, cx| {
            if let Some(activate) = activate.take() {
                activate(window, cx);
                window.refresh();
            }
        })
        .on_a11y_action(unchanged, |_, _, _| {})
}

// Buttons

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnStyle {
    /// At most one per screen.
    Primary,
    Secondary,
    /// Only for deleting what cannot be brought back.
    Danger,
}

#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    label: SharedString,
    name: Option<SharedString>,
    style: BtnStyle,
    icon: Option<IconName>,
    small: bool,
    compact: bool,
    large: bool,
    width: Option<Pixels>,
    says: bool,
    on_raised: bool,
    disabled: bool,
    selected: bool,
    expanded: Option<bool>,
    /// An arrow after the words shows whether it is open.
    arrow: bool,
    reason: Option<SharedString>,
    tab_stop: bool,
    /// What goes on while the press of it is not done with.
    turns: Option<SharedString>,
    focus: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, style: BtnStyle) -> Btn {
    Btn {
        id: id.into(),
        label: label.into(),
        name: None,
        style,
        icon: None,
        small: false,
        compact: false,
        large: false,
        width: None,
        says: false,
        on_raised: false,
        disabled: false,
        selected: false,
        expanded: None,
        arrow: false,
        reason: None,
        tab_stop: true,
        turns: None,
        focus: None,
        on_click: None,
    }
}

impl Btn {
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// What the button is read as, if the label alone does not say what it is
    /// about, such as "겨울 서버 다시 시도".
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// For a button inside a notice.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// For a button in a line of a list or in a card of one line.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// For the big button of the launcher, which keeps its width while its words change.
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// So wide whatever it says, for buttons one below another.
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// While `says`, it only tells what goes on: it takes no press, and is not
    /// dimmed, as it is to be read.
    pub fn says(mut self, says: bool) -> Self {
        self.says = says;
        self
    }

    /// For one of the many buttons of a list, of which the keyboard stops only
    /// at those of the chosen line.
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }

    /// For a secondary button in a popup, which has the button's own color.
    pub fn on_raised(mut self) -> Self {
        self.on_raised = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// For a button that shows and hides more below it.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// [`Self::expanded`] with an arrow after the words: down while what it
    /// shows is closed, up while it is open. The words stay as they are.
    pub fn arrow(mut self, open: bool) -> Self {
        self.arrow = true;
        self.expanded(open)
    }

    /// Why it is disabled: shown under the mouse and read aloud.
    pub fn reason(mut self, reason: impl Into<SharedString>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// While `turns`, a ring turns on it and it takes no press: what its last
    /// press began is waited for. `name` says for what.
    pub fn turns(mut self, turns: bool, name: impl Into<SharedString>) -> Self {
        self.turns = turns.then(|| name.into());
        self
    }

    /// Lets the caller move the focus to the button.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Selectable for Btn {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for Btn {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&self.id, window, cx));
        let (background, hover, front, style) = match self.style {
            BtnStyle::Primary => (
                color::ACCENT,
                color::ACCENT_HOVER,
                color::ON_ACCENT,
                text::HEADING,
            ),
            BtnStyle::Secondary if self.on_raised => {
                (color::OVER, color::OVER, color::TEXT, text::LABEL)
            }
            BtnStyle::Secondary => (color::RAISED, color::OVER, color::TEXT, text::LABEL),
            BtnStyle::Danger => (color::FAIL_BG, color::FAIL_BG, color::FAIL, text::LABEL),
        };
        let (height, padding, corner) = if self.small {
            (size::CONTROL_SMALL, size::CONTROL_SMALL_PAD, radius::BADGE)
        } else if self.compact {
            (
                size::CONTROL_COMPACT,
                size::CONTROL_SMALL_PAD,
                radius::CONTROL,
            )
        } else {
            (size::CONTROL, size::CONTROL_PAD, radius::CONTROL)
        };

        // A button whose press is waited for takes no other one, and is not
        // paled: its ring is to be seen.
        let waits = self.turns.is_some();
        // One that only says something is not to be pressed, and not paled.
        let disabled = self.disabled || self.says || waits;
        let dimmed = self.disabled && !waits;
        let hover = if waits { background } else { hover };
        // The ring takes the place of the sign. Where there is none, it and
        // its gap are paid for from the sides, so that the width stays.
        let (ring_side, padding, gap) = if waits && self.icon.is_none() {
            let paid = (size::BUTTON_RING + size::BUTTON_RING_GAP) / 2.;
            (size::BUTTON_RING, padding - paid, size::BUTTON_RING_GAP)
        } else {
            (size::ICON, padding, size::CONTROL_GAP)
        };
        let sign = self.icon.filter(|_| !waits);
        let arrow = self.expanded.filter(|_| self.arrow).map(|open| {
            let (id, name) = if open {
                ("arrow-open", IconName::ChevronUp)
            } else {
                ("arrow-closed", IconName::ChevronDown)
            };
            div()
                .id(id)
                .test_support()
                .flex_none()
                .child(icon(name, size::ICON, front))
        });

        Button::new(self.id)
            .track_focus(&focus)
            .tab_stop(self.tab_stop)
            .accessibility_label(self.name.unwrap_or_else(|| self.label.clone()))
            .disabled(disabled)
            .when_some(self.expanded, |this, expanded| {
                match self.on_click.clone().filter(|_| !disabled) {
                    Some(handler) => expandable(this, expanded, move |window, cx| {
                        handler(&ClickEvent::default(), window, cx);
                    }),
                    None => this.aria_expanded(expanded),
                }
            })
            .relative()
            .flex_none()
            .h(height)
            .map(|this| match self.width {
                Some(width) => this.w(width),
                None => this.px(padding),
            })
            .when(self.large, |this| this.min_w(size::LAUNCHER_BUTTON_WIDTH))
            .gap(gap)
            .rounded(corner)
            .bg(if self.selected { hover } else { background })
            .text(style)
            .text_color(front)
            .whitespace_nowrap()
            .hover(move |style| style.bg(hover))
            .when(dimmed, |this| this.opacity(tokens::DISABLED_OPACITY))
            .when(!disabled, |this| this.cursor_pointer())
            .when_some(self.reason, |this, reason| {
                let shown = reason.clone();
                this.aria_description(reason)
                    .tooltip(move |window, cx| tip(shown.clone(), window, cx))
            })
            .children(
                self.turns
                    .map(|name| turning("turning", name).on_button(ring_side, front)),
            )
            .children(sign.map(|name| icon(name, size::ICON, front)))
            .child(self.label.clone().test_text(self.label))
            .children(arrow)
            .children(focus_mark(&focus, corner, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            })
    }
}

#[derive(IntoElement)]
pub struct IconBtn {
    id: ElementId,
    icon: IconName,
    name: SharedString,
    side: Pixels,
    icon_size: Pixels,
    corner: Pixels,
    on_raised: bool,
    filled: bool,
    disabled: bool,
    selected: bool,
    /// The popup that it opens is open.
    opened: bool,
    expanded: Option<bool>,
    /// For the server rail, where its tooltip stands beside it.
    rail: bool,
    tab_stop: bool,
    dot: Option<Dot>,
    mark: Option<Glide>,
    focus: Option<FocusHandle>,
    description: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

/// A button without a visible label. `name` is read aloud and shown under the
/// mouse.
pub fn icon_button(id: impl Into<ElementId>, icon: IconName, name: &str) -> IconBtn {
    IconBtn {
        id: id.into(),
        icon,
        name: SharedString::new(name),
        side: size::ICON_BUTTON,
        icon_size: size::ICON,
        corner: radius::CONTROL,
        on_raised: false,
        filled: false,
        disabled: false,
        selected: false,
        opened: false,
        expanded: None,
        rail: false,
        tab_stop: true,
        dot: None,
        mark: None,
        focus: None,
        description: None,
        on_click: None,
    }
}

impl IconBtn {
    /// For a title or a row of a list.
    pub fn small(mut self) -> Self {
        self.side = size::ICON_BUTTON_SMALL;
        self
    }

    /// For the server rail.
    pub fn large(mut self) -> Self {
        self.side = size::ICON_BUTTON_LARGE;
        self.icon_size = size::NAV_ICON;
        self.corner = radius::SERVER;
        self.rail = true;
        self
    }

    /// For a large one that has something new. The name should say it too.
    pub fn dot(mut self, dot: Option<Dot>) -> Self {
        self.dot = dot;
        self
    }

    /// Leaves the ground it has while it is selected to the mark of the row it
    /// is in, which glides to it.
    pub fn mark(mut self, mark: &Glide) -> Self {
        self.mark = Some(mark.clone());
        self
    }

    /// For a line of a popup.
    pub fn tiny(mut self) -> Self {
        self.side = size::ICON_BUTTON_TINY;
        self.corner = radius::TINY;
        self
    }

    /// For the end of a field: it has a color of its own there.
    pub fn in_field(mut self) -> Self {
        self.side = size::FIELD_BUTTON;
        self.corner = radius::TINY;
        self.filled = true;
        self
    }

    /// For a popup, which has the color the button takes under the mouse.
    pub fn on_raised(mut self) -> Self {
        self.on_raised = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// For a button that shows and hides more below it.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// For one of the many buttons of a list, of which the keyboard stops only
    /// at those of the chosen line.
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }

    /// Lets the caller move the focus to the button.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Read after the name: the state the button shows without a word.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Selectable for IconBtn {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    // Kept apart from selected: a button can be on and have no list.
    fn open(mut self, open: bool) -> Self {
        self.opened = open;
        self.selected |= open;
        self
    }

    fn is_open(&self) -> bool {
        self.opened
    }
}

impl RenderOnce for IconBtn {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&self.id, window, cx));
        let wanted = Tip {
            name: self.name.clone(),
            beside: self.rail,
            quiet: self.opened,
        };
        let front = if self.selected || self.filled {
            color::TEXT
        } else {
            color::DIM
        };
        let (mark, selected) = (self.mark, self.selected);
        let grounded = self.filled || (selected && mark.is_none());
        let button = Button::new(self.id.clone())
            .track_focus(&focus)
            .tab_stop(self.tab_stop)
            .accessibility_label(self.name)
            .when_some(self.description, |this, description| {
                this.aria_description(description)
            })
            .disabled(self.disabled)
            .when_some(self.expanded, |this, expanded| {
                match self.on_click.clone().filter(|_| !self.disabled) {
                    Some(handler) => expandable(this, expanded, move |window, cx| {
                        handler(&ClickEvent::default(), window, cx);
                    }),
                    None => this.aria_expanded(expanded),
                }
            })
            .group(HOVER)
            .relative()
            .flex_none()
            .size(self.side)
            .rounded(self.corner)
            .when(grounded, |this| this.bg(color::RAISED))
            .hover(move |style| {
                style.bg(if self.on_raised || self.filled {
                    color::OVER
                } else {
                    color::RAISED
                })
            })
            .child(
                icon(self.icon, self.icon_size, front)
                    .id("icon")
                    .when(!self.disabled, |icon| {
                        icon.group_hover(HOVER, |style| style.text_color(color::TEXT))
                    }),
            )
            .map(|this| {
                if self.disabled {
                    this.opacity(tokens::DISABLED_OPACITY)
                } else {
                    this.cursor_pointer()
                }
            })
            .children(self.dot.map(|dot| {
                div()
                    .absolute()
                    .top(size::RING_DOT_INSET)
                    .right(size::RING_DOT_INSET)
                    .child(status_dot(dot))
            }))
            .children(focus_mark(&focus, self.corner, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            });
        let button = tipped(button, &self.id, wanted, window, cx);
        match mark {
            Some(mark) => mark.on(selected, button),
            None => button.into_any_element(),
        }
    }
}

// The menu

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    /// Something the user has not seen yet.
    New(u32),
    /// Just how many there are.
    Count(u32),
}

impl Badge {
    fn spoken(self) -> String {
        match self {
            Self::New(count) => format!("새 항목 {count}개"),
            Self::Count(count) => format!("{count}개"),
        }
    }
}

/// The column of menu items. It changes its width when it is folded.
#[derive(IntoElement)]
pub struct NavMenu {
    id: ElementId,
    folded: bool,
    name: Option<SharedString>,
    mark: Option<Glide>,
    children: Vec<AnyElement>,
}

pub fn nav_menu(id: impl Into<ElementId>, folded: bool) -> NavMenu {
    NavMenu {
        id: id.into(),
        folded,
        name: None,
        mark: None,
        children: Vec::new(),
    }
}

impl NavMenu {
    /// What the menu is read as, such as "참나무 마을 메뉴".
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The mark of the chosen item, the same that its items got with
    /// [`NavItem::mark`].
    pub fn mark(mut self, mark: Glide) -> Self {
        self.mark = Some(mark.rounded(radius::CONTROL));
        self
    }
}

impl ParentElement for NavMenu {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for NavMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let width = transition(
            (self.id.clone(), "width"),
            if self.folded {
                size::NAV_FOLDED
            } else {
                size::NAV
            },
            Transition::new(motion::MOVE).easing(slowing()),
            window,
            cx,
        );
        div()
            .id(self.id)
            .test_support()
            .role(Role::Navigation)
            .when_some(self.name, |this, name| this.aria_label(name))
            .relative()
            .w(width)
            .h_full()
            .flex_none()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(size::NAV_ITEM_GAP)
            .px(size::NAV_PAD_X)
            .py(size::NAV_PAD_Y)
            .rounded_tl(radius::NAV)
            .bg(color::NAV)
            .children(self.mark)
            .children(self.children)
    }
}

#[derive(IntoElement)]
pub struct NavItem {
    id: ElementId,
    icon: IconName,
    label: SharedString,
    selected: bool,
    badge: Option<Badge>,
    folded: bool,
    mark: Option<Glide>,
    on_click: Option<ClickHandler>,
}

/// One line of the menu. Folded, only the icon stays and the label moves to
/// the tooltip.
pub fn nav_item(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    selected: bool,
    badge: Option<Badge>,
    folded: bool,
) -> NavItem {
    NavItem {
        id: id.into(),
        icon,
        label: label.into(),
        selected,
        badge,
        folded,
        mark: None,
        on_click: None,
    }
}

impl NavItem {
    /// Leaves its ground to the mark of the menu, which glides to it.
    pub fn mark(mut self, mark: &Glide) -> Self {
        self.mark = Some(mark.clone());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    fn badge(badge: Badge, folded: bool, selected: bool) -> Div {
        let (count, background, front, dot) = match badge {
            Badge::New(count) => (count, color::ACCENT, color::ON_ACCENT, color::BAR),
            Badge::Count(count) if selected => (count, color::OVER, color::TEXT, color::FAINT),
            Badge::Count(count) => (count, color::RAISED, color::TEXT, color::FAINT),
        };
        if folded {
            return div()
                .absolute()
                .top(size::NAV_DOT_TOP)
                .right(size::NAV_DOT_RIGHT)
                .size(size::DOT)
                .rounded(radius::ROUND)
                .bg(dot);
        }
        div()
            .flex_none()
            .min_w(size::BADGE_MIN)
            .px(size::BADGE_PAD_X)
            .py(size::BADGE_PAD_Y)
            .flex()
            .justify_center()
            .rounded(radius::BADGE)
            .bg(background)
            .text(text::BADGE)
            .text_color(front)
            .child(count.to_string())
    }
}

impl RenderOnce for NavItem {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(&self.id, window, cx);
        let lit = turn(self.id.clone(), self.selected, window, cx);
        let front = mix(color::DIM, color::TEXT, lit);
        let name = self.label.clone();
        let mark = self.mark;
        let shown = self.selected.then(|| "지금 보는 화면".to_owned());
        let badge = self.badge.map(Badge::spoken);
        let described: Vec<_> = shown.into_iter().chain(badge).collect();
        let item = Button::new(self.id)
            .track_focus(&focus)
            .accessibility_label(self.label.clone())
            // Windows offers no press of a button that is called selected.
            .when(!described.is_empty(), |this| {
                this.aria_description(described.join(", "))
            })
            .when(self.folded, |this| {
                this.tooltip(move |window, cx| tip(name.clone(), window, cx))
            })
            .group(HOVER)
            .relative()
            .flex_none()
            .w_full()
            .h(size::NAV_ITEM)
            .px(size::NAV_ITEM_PAD)
            .gap(size::NAV_ICON_GAP)
            .justify_start()
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .text(text::LABEL)
            .text_color(front)
            .when(self.selected && mark.is_none(), |this| {
                this.bg(color::RAISED)
            })
            .hover_unless(self.selected, |style| {
                style.bg(color::RAIL).text_color(color::TEXT)
            })
            .child(
                icon(self.icon, size::NAV_ICON, front)
                    .id("icon")
                    .group_hover(HOVER, |style| style.text_color(color::TEXT)),
            )
            .when(!self.folded, |this| {
                this.child(div().flex_1().min_w_0().truncate().child(self.label))
            })
            .children(
                self.badge
                    .map(|badge| NavItem::badge(badge, self.folded, self.selected)),
            )
            .children(focus_mark(&focus, radius::CONTROL, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            });
        match mark {
            Some(mark) => mark.on(self.selected, item),
            None => item.into_any_element(),
        }
    }
}

// Choices

/// An element that can still be styled. Its type differs in tests.
trait Part: StatefulInteractiveElement + ParentElement + Styled + IntoElement {}

impl<T: StatefulInteractiveElement + ParentElement + Styled + IntoElement> Part for T {}

/// Where a row of choices is: the chosen one, which is also the only one that
/// can have the focus. Because the whole row has a single focus handle, the
/// focus cannot be somewhere else than the choice, whoever changes it.
///
/// The rows of `gpui-kit` give every choice its own focus and move on from
/// the focused one, so a choice changed by the caller leaves the focus behind.
#[derive(Clone)]
struct Place {
    focus: FocusHandle,
    /// What the caller says, which can be past the end of a list that got
    /// shorter.
    selected: usize,
    /// The same within the list. `None` if the list is empty.
    current: Option<usize>,
    count: usize,
    on_select: Option<SelectHandler>,
    /// Choosing the one that is on is told too.
    again: bool,
    /// Those that cannot be chosen; empty if all can.
    blocked: Rc<[bool]>,
    /// A tab list whose tabs stand one above the other, not side by side.
    upright: bool,
}

impl Place {
    fn new(
        id: &ElementId,
        selected: usize,
        count: usize,
        on_select: Option<SelectHandler>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        Self {
            focus: keyed_focus(id, window, cx).tab_index(0).tab_stop(true),
            selected,
            current: count.checked_sub(1).map(|last| selected.min(last)),
            count,
            on_select,
            again: false,
            blocked: Rc::default(),
            upright: false,
        }
    }

    fn is_blocked(&self, ix: usize) -> bool {
        self.blocked.get(ix).copied().unwrap_or(false)
    }

    /// The first that can be chosen.
    fn first_open(&self) -> usize {
        (0..self.count)
            .find(|ix| !self.is_blocked(*ix))
            .unwrap_or_default()
    }

    /// Nothing is chosen yet: the first can have the focus instead.
    fn unset(mut self) -> Self {
        self.selected = usize::MAX;
        self.current = None;
        self
    }

    /// The chosen one, if it can have the focus.
    fn at(&self) -> Option<usize> {
        self.current.filter(|current| !self.is_blocked(*current))
    }

    /// The choice that has the focus of the row.
    fn holds_focus(&self, ix: usize) -> bool {
        self.at()
            .map_or(ix == self.first_open(), |current| current == ix)
    }

    fn select(&self, ix: usize, window: &mut Window, cx: &mut App) {
        if let Some(handler) = &self.on_select {
            handler(ix, window, cx);
        }
    }

    /// The element around the choices, which answers their keys.
    fn row(&self, id: ElementId, role: Role) -> impl Part + use<> {
        let place = self.clone();
        div().id(id).test_support().role(role).on_key_down(
            move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let key = event.keystroke.key.as_str();
                if let Some(ix) = place.open_after(key, role) {
                    cx.stop_propagation();
                    if ix != place.selected {
                        place.select(ix, window, cx);
                    }
                }
            },
        )
    }

    /// [`Self::after`], passing over what cannot be chosen.
    fn open_after(&self, key: &str, role: Role) -> Option<usize> {
        let mut at = self.after(key, role)?;
        // Onward the same way; from either end the other one is next.
        let back = matches!(key, "left" | "up" | "end");
        for _ in 0..self.count {
            if !self.is_blocked(at) {
                return Some(at);
            }
            let step = if back { self.count - 1 } else { 1 };
            at = (at + step) % self.count;
        }
        None
    }

    /// Where a key leads. The ends are joined.
    fn after(&self, key: &str, role: Role) -> Option<usize> {
        let last = self.count.checked_sub(1)?;
        // An upright list has nothing at its sides.
        if self.upright && matches!(key, "left" | "right") {
            return None;
        }
        let Some(current) = self.at() else {
            return matches!(key, "left" | "up" | "right" | "down").then(|| self.first_open());
        };
        let tabs = role == Role::TabList;
        match key {
            "up" | "down" if tabs && !self.upright => None,
            "left" | "up" => Some(current.checked_sub(1).unwrap_or(last)),
            "right" | "down" => Some(if current == last { 0 } else { current + 1 }),
            "home" if tabs => Some(0),
            "end" if tabs => Some(last),
            _ => None,
        }
    }

    fn choice(
        &self,
        id: ElementId,
        ix: usize,
        role: Role,
        name: SharedString,
    ) -> impl Part + use<> {
        let is_current = self.current == Some(ix);
        let holds_focus = self.holds_focus(ix);
        let place = self.clone();
        div()
            .id(id)
            .test_support()
            .role(role)
            .aria_label(name)
            .aria_selected(is_current)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(self.count)
            .when(holds_focus, |this| this.track_focus(&self.focus))
            // A dialog takes an Enter that nobody claims as its answer.
            .on_key_down(|event, window, _| {
                let keystroke = &event.keystroke;
                if keystroke.key == "enter" && !keystroke.modifiers.modified() {
                    window.prevent_default();
                }
            })
            .on_click(move |_, window, cx| {
                window.focus(&place.focus, cx);
                // Asking again for the open tab is told to the caller; a
                // radio that is on stays on, told only to who asks for it.
                if role == Role::Tab || place.again || ix != place.selected {
                    place.select(ix, window, cx);
                }
            })
    }

    fn radio(&self, id: ElementId, ix: usize, name: SharedString) -> impl Part + use<> {
        // Screen readers read one or the other state.
        self.choice(id, ix, Role::RadioButton, name)
            .aria_toggled(if self.current == Some(ix) {
                Toggled::True
            } else {
                Toggled::False
            })
    }

    fn mark(&self, ix: usize, radius: Pixels, window: &Window) -> Option<Div> {
        self.holds_focus(ix)
            .then(|| focus_mark(&self.focus, radius, window))
            .flatten()
    }
}

#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    options: Vec<SharedString>,
    selected: usize,
    of: Option<SharedString>,
    name: Option<SharedString>,
    surface: Surface,
    none_chosen: bool,
    told_again: bool,
    on_select: Option<SelectHandler>,
}

/// Two or three choices side by side. In a card, unless [`Segmented::on`] says
/// else.
pub fn segmented(id: impl Into<ElementId>, options: &[&str], selected: usize) -> Segmented {
    Segmented {
        id: id.into(),
        options: options.iter().map(SharedString::new).collect(),
        selected,
        of: None,
        name: None,
        surface: Surface::Card,
        none_chosen: false,
        told_again: false,
        on_select: None,
    }
}

impl Segmented {
    /// The value is none of the choices: none is marked, and the first can
    /// have the focus.
    pub fn none_chosen(mut self, none: bool) -> Self {
        self.none_chosen = none;
        self
    }

    /// Tells also of the choice that is on when it is asked for again: for a
    /// caller that may still be looking at another one.
    pub fn told_again(mut self) -> Self {
        self.told_again = true;
        self
    }

    /// What the choices are of, where several such stand together: a screen
    /// reader says it with each.
    pub fn of(mut self, name: impl Into<SharedString>) -> Self {
        self.of = Some(name.into());
        self
    }

    /// What the choice is, for a screen reader.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// What it stands on.
    pub fn on(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let place = Place::new(
            &self.id,
            self.selected,
            self.options.len(),
            self.on_select,
            window,
            cx,
        );
        let place = if self.none_chosen {
            place.unset()
        } else {
            place
        };
        let place = Place {
            again: self.told_again,
            ..place
        };
        let of = self.of.clone();
        let mark = glide((self.id.clone(), "chosen"), place.current).rounded(radius::BADGE);
        let options: Vec<_> = self
            .options
            .into_iter()
            .enumerate()
            .map(|(ix, label)| {
                let id = ElementId::from((self.id.clone(), ix.to_string()));
                let selected = place.current == Some(ix);
                let name = match &of {
                    Some(of) => format!("{label}, {of}").into(),
                    None => label.clone(),
                };
                let lit = turn(id.clone(), selected, window, cx);
                let option = place
                    .radio(id, ix, name)
                    .relative()
                    .flex()
                    .items_center()
                    .h(size::CONTROL_SMALL)
                    .px(size::CONTROL_SMALL_PAD)
                    .rounded(radius::BADGE)
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text(text::LABEL)
                    .text_color(mix(color::DIM, color::TEXT, lit))
                    .hover_unless(selected, |style| style.text_color(color::TEXT))
                    .child(label.clone().test_text(label))
                    .children(place.mark(ix, radius::BADGE, window));
                mark.on(selected, option)
            })
            .collect();
        place
            .row(self.id, Role::RadioGroup)
            .aria_orientation(Orientation::Horizontal)
            .when_some(self.name.or(self.of), |this, name| this.aria_label(name))
            .relative()
            .flex()
            .flex_none()
            .p(size::SEGMENTED_PAD)
            .gap(size::SEGMENTED_GAP)
            .rounded(radius::CONTROL)
            .bg(self.surface.ground_of_choices())
            .child(mark)
            .children(options)
    }
}

#[derive(IntoElement)]
pub struct RadioRows {
    id: ElementId,
    rows: Vec<(SharedString, SharedString)>,
    selected: usize,
    name: Option<SharedString>,
    on_select: Option<SelectHandler>,
}

/// Choices: `(label, help)`, where the help is empty if the label says it all.
/// Goes in a card.
pub fn radio_rows(id: impl Into<ElementId>, rows: &[(&str, &str)], selected: usize) -> RadioRows {
    RadioRows {
        id: id.into(),
        rows: rows
            .iter()
            .map(|(label, help)| (SharedString::new(label), SharedString::new(help)))
            .collect(),
        selected,
        name: None,
        on_select: None,
    }
}

impl RadioRows {
    /// What the choice is, for a screen reader.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for RadioRows {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let place = Place::new(
            &self.id,
            self.selected,
            self.rows.len(),
            self.on_select,
            window,
            cx,
        );
        let rows: Vec<_> = self
            .rows
            .into_iter()
            .enumerate()
            .map(|(ix, (label, help))| {
                let id = ElementId::from((self.id.clone(), ix.to_string()));
                let selected = place.current == Some(ix);
                let lit = turn(id.clone(), selected, window, cx);
                let mark = div()
                    .mt(size::RADIO_TOP)
                    .size(size::RADIO)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius::ROUND)
                    .bg(mix(color::RAISED, color::ACCENT, lit))
                    .when(lit > 0., |this| {
                        this.child(
                            div()
                                .size(size::RADIO_DOT)
                                .rounded(radius::ROUND)
                                .bg(color::ON_ACCENT)
                                .risen(lit, Pixels::ZERO),
                        )
                    });
                place
                    .radio(id, ix, label.clone())
                    .when(!help.is_empty(), |this| this.aria_description(help.clone()))
                    .relative()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(size::RADIO_TEXT_GAP)
                    .px(size::RADIO_ROW_PAD_X)
                    .py(size::RADIO_ROW_PAD_Y)
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .bg(mix(color::MAIN, color::RAISED, lit))
                    .child(mark)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text(text::LABEL).child(label))
                            // An empty line would still take its height.
                            .children((!help.is_empty()).then(|| {
                                div().text(text::CAPTION).text_color(color::DIM).child(help)
                            })),
                    )
                    .children(place.mark(ix, radius::CONTROL, window))
            })
            .collect();
        place
            .row(self.id, Role::RadioGroup)
            .when_some(self.name, |this, name| this.aria_label(name))
            .aria_orientation(Orientation::Vertical)
            .w_full()
            .flex()
            .flex_col()
            .gap(size::RADIO_ROW_GAP)
            .children(rows)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabItem {
    pub label: SharedString,
    /// Shown under the mouse, such as the name of the file.
    pub tooltip: Option<SharedString>,
    /// Optional count badge displayed beside the label.
    pub count: Option<u32>,
}

impl TabItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            tooltip: None,
            count: None,
        }
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn count(mut self, count: Option<u32>) -> Self {
        self.count = count;
        self
    }
}

#[derive(IntoElement)]
pub struct TabRow {
    id: ElementId,
    items: Vec<TabItem>,
    selected: usize,
    none: bool,
    name: Option<SharedString>,
    focus: Option<FocusHandle>,
    on_select: Option<SelectHandler>,
}

/// Four or more choices, or a number of them that changes. The arrow keys
/// choose right away.
pub fn tabs(id: impl Into<ElementId>, items: &[TabItem], selected: usize) -> TabRow {
    TabRow {
        id: id.into(),
        items: items.to_vec(),
        selected,
        none: false,
        name: None,
        focus: None,
        on_select: None,
    }
}

impl TabRow {
    /// Has the chosen tab take the focus of this handle, so that it can be
    /// given to it.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// What the tabs are of, for a screen reader.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Shows none as chosen, as while something else than a tab is shown. Each
    /// of them can then be chosen, also the one that was.
    pub fn none_chosen(mut self, none: bool) -> Self {
        self.none = none;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

struct TabScroll {
    handle: ScrollHandle,
    shown: Option<usize>,
    /// Of what scrolls, as it was last laid out.
    size: Option<Size<Pixels>>,
}

/// The handle of what scrolls a list of tabs. It brings a newly chosen child
/// into view, but leaves the list where the user scrolled it. The second part
/// goes after what scrolls: when that gets another size, a chosen child that
/// was in view is brought into view again.
fn scrolled_to(
    id: &ElementId,
    child: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> (ScrollHandle, impl IntoElement + use<>) {
    let scroll: Entity<TabScroll> =
        window.use_keyed_state((id.clone(), "scroll"), cx, |_, _| TabScroll {
            handle: ScrollHandle::new(),
            shown: None,
            size: None,
        });
    let handle = scroll.update(cx, |scroll, _| {
        if scroll.shown != child {
            scroll.shown = child;
            if let Some(child) = child {
                scroll.handle.scroll_to_item(child);
            }
        }
        scroll.handle.clone()
    });
    // Only the layout knows the new size.
    let watch = canvas(
        move |_, _, cx| {
            let (handle, before) = scroll.update(cx, |scroll, _| {
                let now = scroll.handle.bounds().size;
                (scroll.handle.clone(), scroll.size.replace(now))
            });
            let view = handle.bounds();
            let resized = before.filter(|before| *before != view.size);
            let Some((child, before)) = child.zip(resized) else {
                return;
            };
            let Some(item) = handle.bounds_for_item(child) else {
                return;
            };
            // Where it is in what is seen, as far as that is scrolled.
            let at = item.origin + handle.offset() - view.origin;
            let within = |seen: Size<Pixels>| {
                let slack = px(0.5);
                at.x >= -slack
                    && at.y >= -slack
                    && at.x + item.size.width <= seen.width + slack
                    && at.y + item.size.height <= seen.height + slack
            };
            if within(before) && !within(view.size) {
                handle.scroll_to_item(child);
                // Shown by the next frame: none is asked for while one is drawn.
                let scroll = scroll.entity_id();
                cx.defer(move |cx| cx.notify(scroll));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0();
    (handle, watch)
}

/// The focus mark of a tab in a list that cuts off what is outside of a tab:
/// within it, where its place is always kept so that nothing moves. `pad` is
/// the room at the sides of the tab, the mark's included.
fn marked_inside<E: Part>(tab: E, pad: Pixels) -> E {
    tab.border(FOCUS_LINE)
        .border_color(color::CLEAR)
        .focus_visible(|style| style.border_color(color::BAR))
        .px(pad - FOCUS_LINE)
}

impl RenderOnce for TabRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut place = Place::new(
            &self.id,
            self.selected,
            self.items.len(),
            self.on_select,
            window,
            cx,
        );
        if self.none {
            place = place.unset();
        }
        if let Some(focus) = self.focus {
            place.focus = focus.tab_index(0).tab_stop(true);
        }
        let (handle, watch) = scrolled_to(&self.id, place.current, window, cx);

        let mark = glide((self.id.clone(), "chosen"), place.current)
            .rounded(radius::CONTROL)
            .clipped();
        let row: Vec<_> = self
            .items
            .into_iter()
            .enumerate()
            .map(|(ix, item)| {
                let is_selected = place.current == Some(ix);
                let badge = item.count.map(|count| {
                    div()
                        .flex_none()
                        .min_w(size::BADGE_MIN)
                        .px(size::BADGE_PAD_X)
                        .py(size::BADGE_PAD_Y)
                        .flex()
                        .justify_center()
                        .rounded(radius::BADGE)
                        .bg(if is_selected {
                            color::OVER
                        } else {
                            color::RAISED
                        })
                        .text(text::BADGE)
                        .text_color(color::TEXT)
                        .child(count.to_string())
                });
                let count_desc = item.count.map(|count| format!("{count}개"));
                let description = match (&item.tooltip, &count_desc) {
                    (Some(tip), Some(count)) => Some(SharedString::from(format!("{tip}, {count}"))),
                    (Some(tip), None) => Some(tip.clone()),
                    (None, Some(count)) => Some(SharedString::from(count.clone())),
                    (None, None) => None,
                };
                let lit = turn((self.id.clone(), ix.to_string()), is_selected, window, cx);
                let tab = place
                    .choice(ix.into(), ix, Role::Tab, item.label.clone())
                    .when_some(description, |this, description| {
                        this.aria_description(description)
                    })
                    .when_some(item.tooltip, |this, tooltip| {
                        this.tooltip(move |window, cx| tip(tooltip.clone(), window, cx))
                    })
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(size::TAB_BADGE_GAP)
                    .h(size::TAB)
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text(text::LABEL)
                    .text_color(mix(color::DIM, color::TEXT, lit))
                    .hover_unless(is_selected, |style| style.text_color(color::TEXT))
                    .child(item.label.clone().test_text(item.label))
                    .children(badge);
                mark.on(is_selected, marked_inside(tab, size::TAB_PAD))
            })
            .collect();

        place
            .row(self.id, Role::TabList)
            .when_some(self.name, |this, name| this.aria_label(name))
            .aria_orientation(Orientation::Horizontal)
            .relative()
            .w_full()
            .min_w_0()
            // Not in the row that scrolls, which counts what is in it.
            .child(mark)
            .child(
                div()
                    .id("scroll")
                    .w_full()
                    .flex()
                    .gap(size::TAB_GAP)
                    .overflow_x_scroll()
                    .track_scroll(&handle)
                    .children(row),
            )
            .child(watch)
    }
}

/// What a line of the [`side_list`] is marked with, at its right end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideMark {
    /// Something new to look at.
    News,
    /// Something there has to be mended.
    Wrong,
}

impl SideMark {
    fn spoken(self) -> &'static str {
        match self {
            Self::News => "새 소식",
            Self::Wrong => "확인 필요",
        }
    }

    fn color(self) -> Rgba {
        match self {
            Self::News => color::ACCENT,
            Self::Wrong => color::FAIL,
        }
    }
}

/// A line of the [`side_list`] that can be chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideItem {
    title: SharedString,
    tooltip: Option<SharedString>,
    mark: Option<SideMark>,
}

impl SideItem {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            tooltip: None,
            mark: None,
        }
    }

    /// Shown under the mouse, such as the name of the file.
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn marked(mut self, mark: Option<SideMark>) -> Self {
        self.mark = mark;
        self
    }
}

/// A line of the [`side_list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideRow {
    Item(SideItem),
    /// A small title above the items that follow. It cannot be chosen.
    Heading(SharedString),
}

#[derive(IntoElement)]
pub struct SideList {
    id: ElementId,
    rows: Vec<SideRow>,
    selected: usize,
    none: bool,
    name: Option<SharedString>,
    focus: Option<FocusHandle>,
    on_select: Option<SelectHandler>,
}

/// The sections of a page, one above the other at its left: [`tabs`] stood on
/// end, where the up and down arrows choose right away. `selected`, and what is
/// told of a choice, count the items and no heading. It is as wide as its place
/// and scrolls where that is not high enough; the bar then stands in the
/// [`size::BAR_ROOM`] after its place, which what is beside it leaves free.
pub fn side_list(id: impl Into<ElementId>, rows: &[SideRow], selected: usize) -> SideList {
    SideList {
        id: id.into(),
        rows: rows.to_vec(),
        selected,
        none: false,
        name: None,
        focus: None,
        on_select: None,
    }
}

impl SideList {
    /// Has the chosen item take the focus of this handle, so that it can be
    /// given to it.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// What the list is of, for a screen reader.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Shows none as chosen, as while what a search found is shown. Each of
    /// them can then be chosen, also the one that was.
    pub fn none_chosen(mut self, none: bool) -> Self {
        self.none = none;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for SideList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Where each item is among the lines, headings included.
        let lines: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, SideRow::Item(_)))
            .map(|(line, _)| line)
            .collect();
        let mut place = Place::new(
            &self.id,
            self.selected,
            lines.len(),
            self.on_select,
            window,
            cx,
        );
        place.upright = true;
        if self.none {
            place = place.unset();
        }
        if let Some(focus) = self.focus {
            place.focus = focus.tab_index(0).tab_stop(true);
        }
        let chosen = place.current.map(|ix| lines[ix]);
        let (handle, watch) = scrolled_to(&self.id, chosen, window, cx);
        let mark = glide((self.id.clone(), "chosen"), place.current)
            .rounded(radius::CONTROL)
            .clipped();

        let mut items = 0;
        let rows: Vec<AnyElement> = self
            .rows
            .into_iter()
            .enumerate()
            .map(|(line, row)| match row {
                SideRow::Heading(title) => div()
                    .id(("side-heading", line))
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .flex_none()
                    .px(size::SIDE_PAD_X)
                    .pt(size::SIDE_HEADING_ABOVE)
                    .pb(size::SIDE_HEADING_BELOW)
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(title.clone().test_text(title))
                    .into_any_element(),
                SideRow::Item(item) => {
                    let ix = items;
                    items += 1;
                    let name = match item.mark {
                        Some(mark) => format!("{}, {}", item.title, mark.spoken()).into(),
                        None => item.title.clone(),
                    };
                    let line = place
                        .choice(ix.into(), ix, Role::Tab, name)
                        .when_some(item.tooltip.clone(), |this, tooltip| {
                            this.aria_description(tooltip)
                        })
                        .when_some(item.tooltip, |this, tooltip| {
                            this.tooltip(move |window, cx| tip(tooltip.clone(), window, cx))
                        })
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(size::CONTROL_GAP)
                        .h(size::SIDE_ROW)
                        .rounded(radius::CONTROL)
                        .cursor_pointer()
                        .text(text::LABEL)
                        .text_color(if place.current == Some(ix) {
                            color::TEXT
                        } else {
                            color::DIM
                        })
                        .hover_unless(place.current == Some(ix), |style| {
                            style.bg(color::CARD).text_color(color::TEXT)
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(item.title.clone().test_text(item.title)),
                        )
                        .children(item.mark.map(|mark| {
                            div()
                                .flex_none()
                                .size(size::DOT)
                                .rounded(radius::ROUND)
                                .bg(mark.color())
                        }));
                    let is_chosen = place.current == Some(ix);
                    mark.on(is_chosen, marked_inside(line, size::SIDE_PAD_X))
                }
            })
            .collect();

        let scrolled = div()
            .id("side-scroll")
            .test_support()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(size::SIDE_GAP)
            .overflow_y_scroll()
            .track_scroll(&handle)
            .children(rows);
        place
            .row(self.id, Role::TabList)
            .when_some(self.name, |this, name| this.aria_label(name))
            .aria_orientation(Orientation::Vertical)
            .relative()
            .w_full()
            .min_h_0()
            .flex()
            .flex_col()
            // Not in the list that scrolls, which counts what is in it.
            .child(mark)
            .child(with_margin_scrollbar(scrolled, "side-bar", &handle))
            .child(watch)
    }
}

#[derive(IntoElement)]
pub struct Breadcrumb {
    id: ElementId,
    parts: Vec<SharedString>,
    name: Option<SharedString>,
    on_select: Option<SelectHandler>,
}

/// The place in the server folder, outermost first.
pub fn breadcrumb(id: impl Into<ElementId>, parts: &[SharedString]) -> Breadcrumb {
    Breadcrumb {
        id: id.into(),
        parts: parts.to_vec(),
        name: None,
        on_select: None,
    }
}

impl Breadcrumb {
    /// What the whole row is read as, such as "폴더 위치: 참나무 마을 / config".
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Breadcrumb {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let last = self.parts.len().saturating_sub(1);
        let mut row = div()
            .id(self.id.clone())
            .when_some(self.name, |this, name| {
                this.role(Role::Navigation).aria_label(name)
            })
            .min_w_0()
            .flex()
            .items_center()
            .gap(size::CRUMB_GAP)
            .text(text::LABEL);
        for (ix, part) in self.parts.into_iter().enumerate() {
            if ix > 0 {
                row = row.child(div().flex_none().text_color(color::FAINT).child("/"));
            }
            let focus = keyed_focus(
                &ElementId::from((self.id.clone(), ix.to_string())),
                window,
                cx,
            );
            let front = if ix == last { color::TEXT } else { color::DIM };
            row = row.child(
                Button::new(ix)
                    .track_focus(&focus)
                    .accessibility_label(part.clone())
                    .relative()
                    .min_w_0()
                    .px(size::CRUMB_PAD_X)
                    .py(size::CRUMB_PAD_Y)
                    .rounded(radius::BADGE)
                    .cursor_pointer()
                    .text(text::LABEL)
                    .text_color(front)
                    .hover(|style| style.bg(color::CARD).text_color(color::TEXT))
                    .child(div().min_w_0().truncate().child(part))
                    .children(focus_mark(&focus, radius::BADGE, window))
                    .when_some(self.on_select.clone(), |this, handler| {
                        this.on_click(move |_, window, cx| handler(ix, window, cx))
                    }),
            );
        }
        row
    }
}

// Many choices

/// One of the [`choice_chips`].
#[derive(Clone, Debug)]
pub struct Chip {
    label: SharedString,
    name: Option<SharedString>,
    description: Option<SharedString>,
    blocked: bool,
}

impl Chip {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            name: None,
            description: None,
            blocked: false,
        }
    }

    /// Cannot be chosen: it is dimmed, the arrows pass over it, and `why` is
    /// read after its name and shown under the mouse.
    pub fn blocked(mut self, why: impl Into<SharedString>) -> Self {
        self.description = Some(why.into());
        self.blocked = true;
        self
    }

    /// What it is read as, if the label alone does not say what it is about.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Read after the name and shown under the mouse.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }
}

#[derive(IntoElement)]
pub struct Chips {
    id: ElementId,
    chips: Vec<Chip>,
    selected: Option<usize>,
    name: Option<SharedString>,
    at_start: bool,
    /// How many cells of one width stand in a line, where they are cells.
    cells: Option<u16>,
    on_select: Option<SelectHandler>,
}

/// One of many, which wrap onto more lines. Nothing has to be chosen yet.
/// Goes in a card.
pub fn choice_chips(id: impl Into<ElementId>, chips: Vec<Chip>, selected: Option<usize>) -> Chips {
    Chips {
        id: id.into(),
        chips,
        selected,
        name: None,
        at_start: false,
        cells: None,
        on_select: None,
    }
}

impl Chips {
    /// Higher chips in cells of one width, `columns` to a line, which take the
    /// whole width there is.
    pub fn cells(mut self, columns: u16) -> Self {
        self.cells = Some(columns);
        self
    }

    /// Lines the chips up from the left, not from the right.
    pub fn at_start(mut self) -> Self {
        self.at_start = true;
        self
    }

    /// What the choice is, for a screen reader.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Chips {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let count = self.chips.len();
        let cells = self.cells;
        let height = match cells {
            Some(_) => size::KIND_CELL,
            None => size::CHOICE_CHIP,
        };
        let selected = self.selected.filter(|ix| *ix < count);
        let mut place = Place::new(
            &self.id,
            selected.unwrap_or_default(),
            count,
            self.on_select,
            window,
            cx,
        );
        if selected.is_none() {
            place = place.unset();
        }
        place.blocked = self.chips.iter().map(|chip| chip.blocked).collect();
        let chips: Vec<_> = self
            .chips
            .into_iter()
            .enumerate()
            .map(|(ix, chip)| {
                let id = ElementId::from((self.id.clone(), ix.to_string()));
                let selected = place.current == Some(ix);
                let name = chip.name.unwrap_or_else(|| chip.label.clone());
                if chip.blocked {
                    return blocked_chip(id, name, chip.label, chip.description)
                        .h(height)
                        .when(cells.is_some(), |this| this.justify_center())
                        .into_any_element();
                }
                let lit = turn(id.clone(), selected, window, cx);
                place
                    .radio(id, ix, name)
                    .when_some(chip.description, |this, description| {
                        let tooltip = description.clone();
                        this.aria_description(description)
                            .tooltip(move |window, cx| tip(tooltip.clone(), window, cx))
                    })
                    .relative()
                    .flex()
                    .items_center()
                    .h(height)
                    .when(cells.is_some(), |this| this.justify_center())
                    .px(size::CHOICE_CHIP_PAD)
                    .rounded(radius::CHIP)
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text(text::LABEL)
                    // They wrap onto more lines, so nothing glides over them.
                    .bg(mix(color::MAIN, color::RAISED, lit))
                    .text_color(mix(color::DIM, color::TEXT, lit))
                    .hover_unless(selected, |style| style.text_color(color::TEXT))
                    .child(chip.label.clone().test_text(chip.label))
                    .children(place.mark(ix, radius::CHIP, window))
                    .into_any_element()
            })
            .collect();
        place
            .row(self.id, Role::RadioGroup)
            .when_some(self.name, |this, name| this.aria_label(name))
            .aria_orientation(Orientation::Horizontal)
            .map(|this| match cells {
                Some(columns) => this.grid().grid_cols(columns).w_full().gap(size::FORM_GAP),
                None => this
                    .flex()
                    .flex_wrap()
                    .when(!self.at_start, |this| this.justify_end())
                    .gap(size::CHOICE_CHIP_GAP),
            })
            .children(chips)
    }
}

/// A chip of [`choice_chips`] that cannot be chosen: read as disabled, and out
/// of the way of the keys.
fn blocked_chip(
    id: ElementId,
    name: SharedString,
    label: SharedString,
    why: Option<SharedString>,
) -> Button {
    Button::new(id)
        .role(Role::RadioButton)
        .accessibility_label(name)
        .disabled(true)
        .tab_stop(false)
        .flex_none()
        .h(size::CHOICE_CHIP)
        .px(size::CHOICE_CHIP_PAD)
        .rounded(radius::CHIP)
        .bg(color::MAIN)
        .text(text::LABEL)
        .text_color(color::DIM)
        .whitespace_nowrap()
        .opacity(tokens::DISABLED_OPACITY)
        .when_some(why, |this, why| {
            let shown = why.clone();
            this.aria_description(why)
                .tooltip(move |window, cx| tip(shown.clone(), window, cx))
        })
        .child(label.clone().test_text(label))
}

// Link

#[derive(IntoElement)]
pub struct Link {
    id: ElementId,
    label: SharedString,
    on_click: Option<ClickHandler>,
}

/// Words that open something in the user's browser.
pub fn link(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Link {
    Link {
        id: id.into(),
        label: label.into(),
        on_click: None,
    }
}

impl Link {
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Link {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(&self.id, window, cx);
        Button::new(self.id)
            .track_focus(&focus)
            .role(Role::Link)
            .accessibility_label(self.label.clone())
            .relative()
            .flex_none()
            .rounded(radius::BADGE)
            .cursor_pointer()
            .text(text::BODY)
            .text_color(color::BAR_2)
            .hover(|style| style.underline())
            .child(self.label.clone().test_text(self.label))
            .children(focus_mark(&focus, radius::BADGE, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            })
    }
}

// What is only read

/// Makes `region`, which scrolls by `handle`, a stop of the keyboard: with the
/// focus on it the arrows, Page Up, Page Down, Home and End scroll it. For what
/// has nothing in it that could take the focus to the rest of it.
pub fn keyboard_scroll<E>(
    region: E,
    name: impl Into<SharedString>,
    corner: Pixels,
    handle: &ScrollHandle,
    focus: &FocusHandle,
    window: &mut Window,
) -> AnyElement
where
    E: StatefulInteractiveElement + IntoElement + 'static,
{
    let focus = focus.clone().tab_stop(true);
    let (handle, at_it) = (handle.clone(), focus.clone());
    let region = region
        .role(Role::Group)
        .aria_label(name.into())
        .track_focus(&focus)
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if !at_it.is_focused(window) || event.keystroke.modifiers.modified() {
                return;
            }
            let page = handle.bounds().size.height;
            let at = handle.offset();
            // Down is below zero.
            let end = -handle.max_offset().y;
            let to = match event.keystroke.key.as_str() {
                "up" => at.y + size::SCROLL_STEP,
                "down" => at.y - size::SCROLL_STEP,
                "pageup" => at.y + page,
                "pagedown" => at.y - page,
                "home" => Pixels::ZERO,
                "end" => end,
                _ => return,
            };
            cx.stop_propagation();
            handle.set_offset(point(at.x, to.max(end).min(Pixels::ZERO)));
            window.refresh();
        });
    div()
        .relative()
        .min_h_0()
        .flex()
        .flex_col()
        .child(region)
        .children(focus_mark(&focus, corner, window))
        .into_any_element()
}

// Scroll bar

/// `region`, which scrolls by `handle`, with a scroll bar that is there while it
/// is longer than its place, so that one sees without scrolling that there is
/// more. The bar lies over the right edge of `region`, which keeps
/// [`size::BAR_ROOM`] there free of what it holds, whether there is a bar or not:
/// nothing moves sideways when it comes. `inset` is how far above and below the
/// bar stops short of `region`: what `region` has around its scrolled part.
pub fn with_scrollbar<H: ScrollbarHandle + Clone>(
    region: impl IntoElement,
    id: &'static str,
    handle: &H,
    inset: Pixels,
) -> Div {
    with_bar(region, Scrollbar::vertical(handle).id(id), handle, inset)
}

/// [`with_scrollbar`] for a list that opens over the page. Most stand on
/// [`color::RAISED`], where the thumb of a card would not be seen: all have a lighter
/// one.
pub fn with_raised_scrollbar<H: ScrollbarHandle + Clone>(
    region: impl IntoElement,
    id: &'static str,
    handle: &H,
    inset: Pixels,
) -> Div {
    let bar = Scrollbar::vertical(handle).id(id);
    let bar = bar.styles(|styles| {
        let styles = styles.thumb(|thumb| thumb.bg(color::MUTE));
        styles
            .thumb_hover(|thumb| thumb.bg(color::DIM))
            .thumb_active(|thumb| thumb.bg(color::DIM))
    });
    with_bar(region, bar, handle, inset)
}

fn with_bar<H: ScrollbarHandle + Clone>(
    region: impl IntoElement,
    bar: Scrollbar,
    handle: &H,
    inset: Pixels,
) -> Div {
    // Tab brings what it reaches into view: gpui asks the parent of the region.
    let revealing =
        Scrollbar::bind_scroll_parent(div(), Rc::new(handle.clone()), ScrollbarAxis::Vertical);
    revealing
        .relative()
        .min_h_0()
        .flex()
        .flex_col()
        .child(region)
        .child(
            div()
                .absolute()
                .top(inset)
                .bottom(inset)
                .left_0()
                .right_0()
                .child(bar.viewport_from_layout()),
        )
}

/// [`with_scrollbar`] for what fills its place from side to side, a page of
/// cards above all: the bar stands in the margin at the right of that place, so
/// that what is scrolled ends where it does without a bar, in line with what is
/// above it.
pub fn with_margin_scrollbar<H: ScrollbarHandle + Clone>(
    region: impl Styled + IntoElement,
    id: &'static str,
    handle: &H,
) -> Div {
    with_scrollbar(region.pr(size::BAR_ROOM), id, handle, Pixels::ZERO).mr(-size::BAR_ROOM)
}

// Small parts

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Run,
    Wait,
    Fail,
    Off,
    /// Something finished that the user has not looked at.
    New,
}

/// Color alone does not tell the state: write it next to the dot, or put it
/// in the tooltip.
pub fn status_dot(kind: Dot) -> impl IntoElement {
    status_dot_sized(kind, size::DOT)
}

/// The rail's dot is larger than the others.
pub(crate) fn status_dot_sized(kind: Dot, side: Pixels) -> impl IntoElement {
    div()
        .size(side)
        .flex_none()
        .rounded(radius::ROUND)
        .bg(match kind {
            Dot::Run => color::RUN,
            Dot::Wait => color::WAIT,
            Dot::Fail => color::FAIL,
            Dot::Off => color::FAINT,
            Dot::New => color::BAR,
        })
}

/// The face of a player, without a picture from anywhere: the first letter of
/// the name on a square.
pub fn face(letter: impl Into<SharedString>, color: Rgba) -> Div {
    div()
        .size(size::FACE)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::BADGE)
        .bg(color)
        .text(text::BADGE)
        .text_color(color::NAV)
        .child(letter.into())
}

/// Never put a card in a card.
pub fn card() -> Div {
    div().min_w_0().rounded(radius::CARD).bg(color::CARD)
}

// Switch and slider

#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    name: SharedString,
    on: bool,
    disabled: bool,
    reason: Option<SharedString>,
    tab_stop: bool,
    focus: Option<FocusHandle>,
    on_change: Option<SwitchHandler>,
}

/// `name` is read aloud; write it next to the switch as well.
pub fn switch(id: impl Into<ElementId>, name: impl Into<SharedString>, on: bool) -> Toggle {
    Toggle {
        id: id.into(),
        name: name.into(),
        on,
        disabled: false,
        reason: None,
        tab_stop: true,
        focus: None,
        on_change: None,
    }
}

impl Toggle {
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Why it is disabled: read aloud with it. Write it where it is seen.
    pub fn reason(mut self, reason: impl Into<SharedString>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// For one of the many switches of a list, of which the keyboard stops only
    /// at that of the chosen line.
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }

    /// Lets the caller move the focus to the switch.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&self.id, window, cx));
        let lit = turn(self.id.clone(), self.on, window, cx);
        let track = mix(color::RAISED, color::ACCENT, lit);
        let thumb = mix(color::DIM, color::ON_ACCENT, lit);
        let way = size::SWITCH_WIDTH - size::SWITCH_THUMB - size::SWITCH_INSET * 2.;
        let left = size::SWITCH_INSET + way * lit;
        Switch::new(self.id)
            .checked(self.on)
            .disabled(self.disabled)
            .accessibility_label(self.name)
            .track_focus(&focus)
            .tab_stop(self.tab_stop)
            .relative()
            .flex_none()
            .w(size::SWITCH_WIDTH)
            .h(size::SWITCH_HEIGHT)
            .rounded(radius::ROUND)
            .bg(track)
            .map(|this| {
                if self.disabled {
                    this.opacity(tokens::DISABLED_OPACITY)
                } else {
                    this.cursor_pointer()
                }
            })
            .child(
                div()
                    .absolute()
                    .top(size::SWITCH_INSET)
                    .left(left)
                    .size(size::SWITCH_THUMB)
                    .rounded(radius::ROUND)
                    .bg(thumb),
            )
            .children(focus_mark(&focus, size::SWITCH_HEIGHT / 2., window))
            .when_some(self.reason, |this, reason| this.aria_description(reason))
            .when_some(self.on_change, |this, handler| {
                this.on_change(move |next, _, window, cx| handler(next, window, cx))
            })
    }
}

#[derive(IntoElement)]
pub struct Check {
    id: ElementId,
    name: SharedString,
    read_as: Option<SharedString>,
    note: Option<SharedString>,
    on: bool,
    disabled: bool,
    on_change: Option<SwitchHandler>,
}

/// A box that is ticked or not, with its name beside it. All of it is pressed,
/// the name too. For a choice of each line; a setting that is on or off has a
/// [`switch`].
pub fn checkbox(id: impl Into<ElementId>, name: impl Into<SharedString>, on: bool) -> Check {
    Check {
        id: id.into(),
        name: name.into(),
        read_as: None,
        note: None,
        on,
        disabled: false,
        on_change: None,
    }
}

impl Check {
    /// What it is read as, where the words beside it do not say of what.
    pub fn read_as(mut self, name: impl Into<SharedString>) -> Self {
        self.read_as = Some(name.into());
        self
    }

    /// A line below the name, which is read after it.
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Check {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(&self.id, window, cx);
        let on = self.on;
        let lit = turn(self.id.clone(), on, window, cx);
        let square = div()
            .id("square")
            .size(size::CHECKBOX)
            .mt(size::CHECK_TOP)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius::BADGE)
            .bg(mix(color::RAISED, color::ACCENT, lit))
            .when(!on && !self.disabled, |this| {
                this.group_hover(HOVER, |style| style.bg(color::OVER))
            })
            .when(lit > 0., |this| {
                let tick = icon(IconName::Check, size::CHECK_ICON, color::ON_ACCENT);
                this.child(div().child(tick).risen(lit, Pixels::ZERO))
            });
        let words = div()
            .flex_1()
            .min_w_0()
            .child(div().text(text::LABEL).child(self.name.clone()))
            .children(
                self.note
                    .clone()
                    .map(|note| div().text(text::CAPTION).text_color(color::DIM).child(note)),
            );
        Checkbox::new(self.id)
            .checked(on)
            .disabled(self.disabled)
            .accessibility_label(self.read_as.unwrap_or(self.name))
            .track_focus(&focus)
            .group(HOVER)
            .relative()
            .flex()
            .items_start()
            .w_full()
            .gap(size::CHECK_GAP)
            .py(size::CHECK_PAD)
            .rounded(radius::CONTROL)
            .map(|this| {
                if self.disabled {
                    this.opacity(tokens::DISABLED_OPACITY)
                } else {
                    this.cursor_pointer()
                }
            })
            .when_some(self.note, |this, note| this.aria_description(note))
            .child(square)
            .child(words)
            .children(focus_mark(&focus, radius::CONTROL, window))
            .when_some(self.on_change, |this, handler| {
                this.on_change(move |state, _, window, cx| {
                    handler(state == CheckboxState::Checked, window, cx)
                })
            })
    }
}

#[derive(IntoElement)]
pub struct SlideBar {
    state: Entity<SliderState>,
    name: SharedString,
    disabled: bool,
    focus: Option<FocusHandle>,
}

/// `state` holds the limits and the value. Write the value next to it.
pub fn slider(state: &Entity<SliderState>, name: impl Into<SharedString>) -> SlideBar {
    SlideBar {
        state: state.clone(),
        name: name.into(),
        disabled: false,
        focus: None,
    }
}

impl SlideBar {
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Lets the caller move the focus to the slider.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }
}

impl RenderOnce for SlideBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&("slider", self.state.entity_id()).into(), window, cx));
        let filled = relative(self.state.read(cx).percentage().end);
        let half = size::SLIDER_THUMB / 2.;
        let taken = focus.clone();
        let bar = Slider::new(&self.state)
            .disabled(self.disabled)
            .accessibility_label(self.name)
            // Unlike the other controls, this one leaves the tab order to us.
            .track_focus(&focus.clone().tab_index(0).tab_stop(!self.disabled))
            .w_full()
            .when(self.disabled, |this| this.opacity(tokens::DISABLED_OPACITY))
            .child(
                SliderTrack::new(&self.state)
                    .disabled(self.disabled)
                    .w_full()
                    .h(size::SLIDER_HEIGHT)
                    .flex()
                    .items_center()
                    .when(!self.disabled, |this| this.cursor_pointer())
                    .child(
                        SliderIndicator::new(&self.state)
                            .relative()
                            .w_full()
                            .h(size::BAR)
                            .rounded(radius::BAR)
                            .bg(color::RAISED)
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(filled)
                                    .rounded(radius::BAR)
                                    .bg(color::BAR),
                            )
                            .child(
                                SliderThumb::new(&self.state)
                                    .disabled(self.disabled)
                                    .absolute()
                                    .left(filled)
                                    .ml(-half)
                                    .top(size::BAR / 2. - half)
                                    .size(size::SLIDER_THUMB)
                                    .rounded(radius::ROUND)
                                    .bg(color::TEXT)
                                    .children(focus_mark(&focus, half, window)),
                            ),
                    ),
            );
        // The bar does not take the focus by itself when it is clicked, and the
        // arrows would then move whatever had it before. Its own handlers keep
        // the click, so it is seen on the way in.
        let usable = !self.disabled;
        div()
            .w_full()
            .capture_any_mouse_down(move |_, window, cx| {
                if usable {
                    window.focus(&taken, cx);
                }
            })
            .child(bar)
    }
}

/// Text of a style in one color, for the places that need nothing else.
pub fn label(content: impl Into<SharedString>, style: TextStyle, color: Rgba) -> Div {
    div().text(style).text_color(color).child(content.into())
}
