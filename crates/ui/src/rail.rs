//! A server in the rail at the left of the window.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    App, ClickEvent, ElementId, Image, IntoElement, ParentElement as _, RenderOnce, Rgba,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window,
    base::Button, div, img, prelude::FluentBuilder as _,
};

use crate::{
    controls::{ClickHandler, Dot, focus_mark, keyed_focus, status_dot_sized, tip},
    tokens::{StyledText as _, color, radius, size, text},
};

#[derive(IntoElement)]
pub struct ServerTile {
    id: ElementId,
    letter: SharedString,
    color: Rgba,
    dot: Dot,
    selected: bool,
    name: SharedString,
    image: Option<Arc<Image>>,
    on_click: Option<ClickHandler>,
}

/// A server as a row of the rail: its tile with the first letter of its name,
/// or its own picture, the dot of its state, and a mark at the window's edge
/// if it is the chosen one. `name` says the server and its state.
pub fn server_tile(
    id: impl Into<ElementId>,
    letter: impl Into<SharedString>,
    color: Rgba,
    dot: Dot,
    selected: bool,
    name: impl Into<SharedString>,
) -> ServerTile {
    ServerTile {
        id: id.into(),
        letter: letter.into(),
        color,
        dot,
        selected,
        name: name.into(),
        image: None,
        on_click: None,
    }
}

impl ServerTile {
    /// The `server-icon.png` of the server, in place of the letter.
    pub fn image(mut self, image: Option<Arc<Image>>) -> Self {
        self.image = image;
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

impl RenderOnce for ServerTile {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(&self.id, window, cx);
        let name = self.name.clone();
        let ring = size::SERVER_DOT + size::SERVER_DOT_RING * 2.;
        let past = -(size::SERVER_DOT_PAST + size::SERVER_DOT_RING);
        let button = Button::new(self.id)
            .track_focus(&focus)
            .accessibility_label(self.name)
            // Windows offers no press of a button that is called selected.
            .when(self.selected, |this| this.aria_description("고른 서버"))
            .tooltip(move |window, cx| tip(name.clone(), window, cx))
            .relative()
            .flex_none()
            .size(size::SERVER_TILE)
            .rounded(radius::SERVER)
            .bg(self.color)
            .cursor_pointer()
            .text(text::SERVER_LETTER)
            .text_color(color::NAV)
            .map(|this| match self.image {
                Some(image) => this.child(
                    img(image)
                        .size(size::SERVER_TILE)
                        .rounded(radius::SERVER)
                        .with_fallback(|| div().into_any_element()),
                ),
                None => this.child(self.letter),
            })
            .children(focus_mark(&focus, radius::SERVER, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            });

        div()
            .relative()
            .w(size::RAIL)
            .h(size::SERVER_TILE)
            .flex_none()
            .flex()
            .justify_center()
            .when(self.selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top((size::SERVER_TILE - size::RAIL_MARK.1) / 2.)
                        .w(size::RAIL_MARK.0)
                        .h(size::RAIL_MARK.1)
                        .rounded_r(radius::RAIL_MARK)
                        .bg(color::TEXT),
                )
            })
            .child(
                div()
                    .relative()
                    .size(size::SERVER_TILE)
                    .child(button)
                    .child(
                        div()
                            .absolute()
                            .right(past)
                            .bottom(past)
                            .size(ring)
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(radius::ROUND)
                            .bg(color::RAIL)
                            .child(status_dot_sized(self.dot, size::SERVER_DOT)),
                    ),
            )
    }
}
