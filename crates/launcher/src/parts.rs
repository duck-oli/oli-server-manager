//! Small parts that more than one page of the window has.

use gpui_kit::{
    App, Div, ElementId, FontFeatures, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, RenderOnce, Rgba, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, TextOverflow, TextRun, Window, anchored, canvas, deferred, div, font,
    prelude::FluentBuilder as _, px,
};
use mcsm_link::State;
use mcsm_ui::{
    Dot, status_dot, tip,
    tokens::{StyledText as _, TextStyle, color, radius, size, text},
};

use crate::backend::{Manager, Reach, Server};

/// A text that is read aloud as it is written.
pub(crate) fn said(id: impl Into<ElementId>, text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id.into())
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .child(text)
}

/// The dot of a server, and its state in words. Without a dot while nobody knows it.
/// Whether this PC is `offline` tells why a manager is away.
pub(crate) fn state_of(
    offline: bool,
    manager: &Manager,
    server: &Server,
) -> (Option<Dot>, &'static str) {
    let there = matches!(manager.reach, Reach::There { .. });
    match server
        .card
        .as_ref()
        .filter(|_| there)
        .map(|card| card.state)
    {
        Some(State::On) => (Some(Dot::Run), "켜짐"),
        Some(State::Starting) => (Some(Dot::Wait), "켜는 중"),
        Some(State::Off) => (Some(Dot::Off), "꺼짐"),
        None => {
            let word = match manager.reach {
                Reach::Connecting => "연결하는 중",
                Reach::Refused => "새 링크 필요",
                Reach::Outdated(_) => "업데이트 필요",
                Reach::Away if offline => "인터넷 끊김",
                Reach::Away | Reach::There { .. } => "연결 안 됨",
            };
            (None, word)
        }
    }
}

/// The ground of the tile of the server that is so far down the rail.
pub(crate) fn colour_of(number: usize, server: &Server) -> Rgba {
    let place = server.color.map_or(number, usize::from);
    color::SERVER_TILES[place % color::SERVER_TILES.len()]
}

pub(crate) fn first_letter(name: &str) -> SharedString {
    let first = name.chars().next().unwrap_or(' ');
    first.to_uppercase().collect::<String>().into()
}

/// The tile before a name in a list.
pub(crate) fn tile(name: &str, ground: Rgba, side: Pixels) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(side)
        .rounded(radius::CONTROL)
        .bg(ground)
        .text(text::HEADING)
        .text_color(color::NAV)
        .child(first_letter(name))
}

/// What is beside the title of a page.
pub(crate) fn chip(
    id: &'static str,
    dot: Option<Dot>,
    text: impl Into<SharedString>,
) -> impl IntoElement {
    div()
        .h(size::CHIP)
        .flex_none()
        .px(size::CHIP_PAD)
        .flex()
        .items_center()
        .gap(size::CHIP_GAP)
        .rounded(radius::CONTROL)
        .bg(color::CARD)
        .whitespace_nowrap()
        .tabular()
        .children(dot.map(status_dot))
        .child(said(id, text))
}

/// The line of a page with its title, and what is at its right end.
pub(crate) fn header(
    title: impl IntoElement,
    chip: Option<impl IntoElement>,
    end: Option<impl IntoElement>,
) -> Div {
    div()
        .flex()
        .flex_none()
        .h(size::CONTROL)
        .items_center()
        .gap(size::HEADER_GAP)
        .mb(size::HEADER_BELOW)
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(size::TITLE_GAP)
                .child(title)
                .children(chip),
        )
        .children(end)
}

/// A line of a card of settings: its name with what goes with it below, and its control
/// at the right. Where the control is called the same, the name is only to be seen.
pub(crate) fn setting(
    name: impl IntoElement,
    under: impl IntoIterator<Item = impl IntoElement>,
    control: Option<impl IntoElement>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(size::FORM_ROW_GAP)
        .min_h(size::FORM_ROW)
        .py(size::FORM_ROW_PAD)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text(text::LABEL).child(name))
                .children(under),
        )
        .children(control)
}

pub(crate) fn caption(what: impl IntoElement) -> Div {
    div().text(text::CAPTION).text_color(color::DIM).child(what)
}

/// What hears whether a name is cut.
type OnCut = Box<dyn Fn(bool, &mut App)>;

/// A name in one line that ends in "…" where there is no room for it. All of it is
/// shown under the mouse, and while `focused`, as there may be no mouse.
#[derive(IntoElement)]
pub(crate) struct Cut {
    id: ElementId,
    text: SharedString,
    style: TextStyle,
    focused: bool,
    whole: Option<SharedString>,
    end: &'static str,
    on_cut: Option<OnCut>,
}

pub(crate) fn cut(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    style: TextStyle,
    focused: bool,
) -> Cut {
    Cut {
        id: id.into(),
        text: text.into(),
        style,
        focused,
        whole: None,
        end: "…",
        on_cut: None,
    }
}

impl Cut {
    /// It is the beginning of a sentence, all of which is shown in its place, and which is
    /// read aloud by what it is in.
    pub(crate) fn of(mut self, whole: impl Into<SharedString>) -> Cut {
        self.whole = Some(whole.into());
        self
    }

    /// What stands at the end where there is no room for all of it.
    pub(crate) fn ending(mut self, end: &'static str) -> Cut {
        self.end = end;
        self
    }

    /// Hears whether there is no room for all of it, once that is another than before.
    pub(crate) fn on_cut(mut self, heard: impl Fn(bool, &mut App) + 'static) -> Cut {
        self.on_cut = Some(Box::new(heard));
        self
    }
}

impl RenderOnce for Cut {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state((self.id.clone(), "cut"), cx, |_, _| false);
        let is_cut = *state.read(cx);
        let (text, style, heard) = (self.text.clone(), self.style, self.on_cut);
        // Only the layout knows how much room there is.
        let measured = canvas(
            move |bounds, window, cx| {
                let mut face = font(style.family);
                face.weight = style.weight;
                face.features = FontFeatures::default();
                let run = TextRun {
                    len: text.len(),
                    font: face,
                    color: color::TEXT.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window
                    .text_system()
                    .layout_line(&text, style.size, &[run], None);
                let now = line.width > bounds.size.width + px(0.5);
                if *state.read(cx) != now {
                    // The next frame shows it: none is asked for while one is drawn.
                    cx.defer(move |cx| {
                        state.update(cx, |is_cut, cx| {
                            *is_cut = now;
                            cx.notify();
                        });
                        if let Some(heard) = &heard {
                            heard(now, cx);
                        }
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let whole = (is_cut && self.focused).then(|| {
            let shown = div()
                .id("whole-name")
                .test_support()
                .role(Role::Tooltip)
                .aria_label(self.text.clone())
                .max_w(size::DIALOG_WIDE)
                .px(size::TOOLTIP_PAD_X)
                .py(size::TOOLTIP_PAD_Y)
                .rounded(radius::BADGE)
                .bg(color::OVER)
                .text(text::CAPTION)
                .text_color(color::TEXT)
                .child(self.text.clone());
            let over = anchored()
                .snap_to_window_with_margin(size::CONTEXT_MARGIN)
                .child(shown);
            div()
                .absolute()
                .left_0()
                .top_full()
                .child(deferred(over).with_priority(1))
        });
        let is_part = self.whole.is_some();
        let name = self.whole.unwrap_or_else(|| self.text.clone());
        div()
            .relative()
            .min_w_0()
            .text(self.style)
            .child(
                div()
                    .id(self.id)
                    .test_support()
                    .when(!is_part, |this| {
                        this.role(Role::Label).aria_label(self.text.clone())
                    })
                    .relative()
                    .min_w_0()
                    .truncate()
                    .text_overflow(TextOverflow::Truncate(self.end.into()))
                    .when(is_cut, |this| {
                        this.tooltip(move |window, cx| tip(name.clone(), window, cx))
                    })
                    .child(self.text)
                    .child(measured),
            )
            .children(whole)
    }
}
