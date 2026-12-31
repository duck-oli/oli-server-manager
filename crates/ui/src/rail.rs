//! A server or a folder of servers in the rail at the left of the window.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    App, ClickEvent, Div, ElementId, Entity, FocusHandle, Image, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, RenderOnce, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, TestSupportExt as _, Window,
    base::Button, div, img, prelude::FluentBuilder as _,
};

use crate::{
    controls::{ClickHandler, Dot, expandable, focus_mark, keyed_focus, status_dot_sized},
    icons::{IconName, icon},
    motion::{Glide, glide},
    names::NameField,
    tips::{Tip, tipped},
    tokens::{self, StyledText as _, color, radius, size, text},
};

#[derive(IntoElement)]
pub struct ServerTile {
    id: SharedString,
    letter: SharedString,
    color: Rgba,
    dot: Option<Dot>,
    selected: bool,
    name: SharedString,
    image: Option<Arc<Image>>,
    in_folder: bool,
    dragged: bool,
    quiet: bool,
    mark: Option<Glide>,
    stops: bool,
    focus: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

/// A server as a row of the rail: its tile with the first letter of its name,
/// or its own picture, the dot of its state, and a mark at the window's edge
/// if it is the chosen one. `name` says the server and its state.
pub fn server_tile(
    id: impl Into<SharedString>,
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
        dot: Some(dot),
        selected,
        name: name.into(),
        image: None,
        in_folder: false,
        dragged: false,
        quiet: false,
        mark: None,
        stops: true,
        focus: None,
        on_click: None,
    }
}

impl ServerTile {
    /// The `server-icon.png` of the server, in place of the letter.
    pub fn image(mut self, image: Option<Arc<Image>>) -> Self {
        self.image = image;
        self
    }

    /// Without a dot, while nobody knows its state.
    pub fn unknown(mut self, unknown: bool) -> Self {
        self.dot = self.dot.filter(|_| !unknown);
        self
    }

    /// In an open folder, on whose color the dot has its ring.
    pub fn in_folder(mut self, in_folder: bool) -> Self {
        self.in_folder = in_folder;
        self
    }

    /// Faded while a copy of it follows the mouse.
    pub fn dragged(mut self, dragged: bool) -> Self {
        self.dragged = dragged;
        self
    }

    /// Without the name under the mouse, while something is dragged over it.
    pub fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        self
    }

    /// The mark of the rail, from [`rail_mark`].
    pub fn mark(mut self, mark: &Glide) -> Self {
        self.mark = Some(mark.clone());
        self
    }

    /// Lets the caller keep the focus on it when it moves.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Whether Tab stops at it, for a row that is one stop and goes on by the arrows.
    pub fn tab_stop(mut self, stops: bool) -> Self {
        self.stops = stops;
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

/// The square of a server, without anything to press.
pub fn server_face(
    letter: impl Into<SharedString>,
    color: Rgba,
    image: Option<Arc<Image>>,
    dot: impl Into<Option<Dot>>,
) -> Div {
    div()
        .relative()
        .size(size::SERVER_TILE)
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::SERVER)
        .bg(color)
        .text(text::SERVER_LETTER)
        .text_color(color::NAV)
        .child(letter_or_picture(letter.into(), image))
        .children(dot.into().map(|dot| dot_on_ring(dot, color::RAIL)))
}

fn letter_or_picture(letter: SharedString, image: Option<Arc<Image>>) -> gpui_kit::AnyElement {
    match image {
        Some(image) => img(image)
            .size(size::SERVER_TILE)
            .rounded(radius::SERVER)
            .with_fallback(|| div().into_any_element())
            .into_any_element(),
        None => letter.into_any_element(),
    }
}

/// The dot of a state, past the lower right corner of a tile, on a ring of the
/// color behind it.
fn dot_on_ring(dot: Dot, behind: Rgba) -> Div {
    let ring = size::SERVER_DOT + size::SERVER_DOT_RING * 2.;
    let past = -(size::SERVER_DOT_PAST + size::SERVER_DOT_RING);
    div()
        .absolute()
        .right(past)
        .bottom(past)
        .size(ring)
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::ROUND)
        .bg(behind)
        .child(status_dot_sized(dot, size::SERVER_DOT))
}

/// The mark of the chosen server or folder at the window's edge. It goes into
/// the list of the tiles, before them.
pub fn rail_mark(chosen: Option<SharedString>) -> Glide {
    glide("rail-mark", chosen)
        .color(color::TEXT)
        .rounded_right(radius::RAIL_MARK)
}

/// A row of the rail: as wide as the rail, with the mark of the chosen one at
/// the window's edge. `id` is that of the tile in it.
fn row(id: &SharedString, height: Pixels, chosen: bool, mark: Option<Glide>) -> Div {
    div()
        .relative()
        .w(size::RAIL)
        .h(height)
        .flex_none()
        .flex()
        .justify_center()
        .when(chosen, |this| {
            let place = div()
                .id(SharedString::from(format!("{id}-mark")))
                .test_support()
                .absolute()
                .left_0()
                .top((height - size::RAIL_MARK.1) / 2.)
                .w(size::RAIL_MARK.0)
                .h(size::RAIL_MARK.1);
            this.child(match mark {
                // Painted by the rail, which has it glide.
                Some(mark) => mark.on(true, place),
                None => place
                    .rounded_r(radius::RAIL_MARK)
                    .bg(color::TEXT)
                    .into_any_element(),
            })
        })
}

impl RenderOnce for ServerTile {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let element = ElementId::from(self.id.clone());
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&element, window, cx));
        let wanted = Tip {
            name: self.name.clone(),
            beside: true,
            quiet: self.quiet,
        };
        let behind = if self.in_folder {
            color::RAISED
        } else {
            color::RAIL
        };
        let button = Button::new(element.clone())
            .track_focus(&focus)
            .tab_stop(self.stops)
            .accessibility_label(self.name)
            // Windows offers no press of a button that is called selected.
            .when(self.selected, |this| this.aria_description("고른 서버"))
            .relative()
            .flex_none()
            .size(size::SERVER_TILE)
            .rounded(radius::SERVER)
            .bg(self.color)
            .cursor_pointer()
            .text(text::SERVER_LETTER)
            .text_color(color::NAV)
            .child(letter_or_picture(self.letter, self.image))
            .children(focus_mark(&focus, radius::SERVER, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            });
        let button = tipped(button, &element, wanted, window, cx);

        row(&self.id, size::SERVER_TILE, self.selected, self.mark)
            .when(self.dragged, |this| this.opacity(tokens::DRAGGED_OPACITY))
            .child(
                div()
                    .relative()
                    .size(size::SERVER_TILE)
                    .child(button)
                    .children(self.dot.map(|dot| {
                        let kind = match dot {
                            Dot::Run => "run",
                            Dot::Wait => "wait",
                            Dot::Fail => "fail",
                            Dot::Off => "off",
                            Dot::New => "new",
                        };
                        dot_on_ring(dot, behind)
                            .id(SharedString::from(format!("{}-dot-{kind}", self.id)))
                            .test_support()
                    })),
            )
    }
}

// Folders

/// A server on the tile of a closed folder.
pub struct Mini {
    pub letter: SharedString,
    pub color: Rgba,
    pub image: Option<Arc<Image>>,
}

#[derive(IntoElement)]
pub struct FolderTile {
    id: SharedString,
    name: SharedString,
    tip: SharedString,
    open: bool,
    minis: Vec<Mini>,
    chosen: bool,
    dragged: bool,
    quiet: bool,
    mark: Option<Glide>,
    stops: bool,
    focus: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

/// A folder of the row of servers. `name` is read aloud and says what is in it,
/// `tip` is what shows under the mouse. Closed, it shows the first four of
/// `minis`, and no state: which of them it is about could not be told. Open, the
/// icon of a folder, and its servers are drawn after it.
pub fn folder_tile(
    id: impl Into<SharedString>,
    name: impl Into<SharedString>,
    tip: impl Into<SharedString>,
    open: bool,
    minis: Vec<Mini>,
) -> FolderTile {
    FolderTile {
        id: id.into(),
        name: name.into(),
        tip: tip.into(),
        open,
        minis,
        chosen: false,
        dragged: false,
        quiet: false,
        mark: None,
        stops: true,
        focus: None,
        on_click: None,
    }
}

impl FolderTile {
    /// Whether Tab stops at it, as for a server.
    pub fn tab_stop(mut self, stops: bool) -> Self {
        self.stops = stops;
        self
    }

    /// It hides the chosen server.
    pub fn chosen(mut self, chosen: bool) -> Self {
        self.chosen = chosen;
        self
    }

    pub fn dragged(mut self, dragged: bool) -> Self {
        self.dragged = dragged;
        self
    }

    pub fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        self
    }

    /// The mark of the rail, from [`rail_mark`].
    pub fn mark(mut self, mark: &Glide) -> Self {
        self.mark = Some(mark.clone());
        self
    }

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

fn minis_of(minis: Vec<Mini>) -> Div {
    let side = size::FOLDER_MINI * 2. + size::FOLDER_MINI_GAP;
    div()
        .w(side)
        .h(side)
        .flex()
        .flex_wrap()
        .content_start()
        .gap(size::FOLDER_MINI_GAP)
        .children(minis.into_iter().take(4).map(|mini| {
            div()
                .size(size::FOLDER_MINI)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::FOLDER_MINI)
                .bg(mini.color)
                .text(text::FOLDER_LETTER)
                .text_color(color::NAV)
                .child(match mini.image {
                    Some(image) => img(image)
                        .size(size::FOLDER_MINI)
                        .rounded(radius::FOLDER_MINI)
                        .with_fallback(|| div().into_any_element())
                        .into_any_element(),
                    None => mini.letter.into_any_element(),
                })
        }))
}

fn head_height(open: bool) -> Pixels {
    if open {
        size::FOLDER_HEAD
    } else {
        size::SERVER_TILE
    }
}

/// The square of a folder, without anything to press.
pub fn folder_face(open: bool, minis: Vec<Mini>) -> Div {
    div()
        .relative()
        .w(size::SERVER_TILE)
        .h(head_height(open))
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::SERVER)
        .bg(color::RAISED)
        .map(|this| match open {
            true => this.child(icon(IconName::FolderOpen, size::NAV_ICON, color::DIM)),
            false => this.child(minis_of(minis)),
        })
}

/// The name of a folder over its servers in a list, with a stop of the keyboard for its
/// menu. While the name is changed `field` has its place.
pub fn folder_heading(
    id: impl Into<SharedString>,
    name: impl Into<SharedString>,
    field: Option<Entity<NameField>>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let (id, name) = (id.into(), name.into());
    let focus = keyed_focus(&id.clone().into(), window, cx);
    let head = div()
        .flex()
        .items_center()
        .gap(size::CONTROL_GAP)
        .px(size::HOME_GROUP_PAD_X)
        .mb(size::HOME_GROUP_BELOW)
        .text(text::BADGE)
        .text_color(color::DIM)
        .child(icon(IconName::Folder, size::HOME_GROUP_ICON, color::DIM));
    if let Some(field) = field {
        return head.child(div().w(size::CONTEXT_MENU).child(field));
    }
    let named = div()
        .id(id)
        .test_support()
        .role(Role::Heading)
        .aria_label(name.clone())
        .track_focus(&focus.clone().tab_stop(true))
        .relative()
        .rounded(radius::BADGE)
        .child(name)
        .children(focus_mark(&focus, radius::BADGE, window));
    head.child(named)
}

impl RenderOnce for FolderTile {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let element = ElementId::from(self.id.clone());
        let focus = self
            .focus
            .unwrap_or_else(|| keyed_focus(&element, window, cx));
        let (open, height) = (self.open, head_height(self.open));
        let wanted = Tip {
            name: self.tip.clone(),
            beside: true,
            quiet: self.quiet,
        };
        let handler = self.on_click;
        let button = Button::new(element.clone())
            .track_focus(&focus)
            .tab_stop(self.stops)
            .accessibility_label(self.name)
            .when(self.chosen, |this| this.aria_description("고른 서버"))
            .map(|this| match handler.clone() {
                Some(handler) => expandable(this, open, move |window, cx| {
                    handler(&ClickEvent::default(), window, cx);
                }),
                None => this.aria_expanded(open),
            })
            .relative()
            .flex_none()
            .w(size::SERVER_TILE)
            .h(height)
            .rounded(radius::SERVER)
            .bg(color::RAISED)
            .hover(|style| style.bg(color::OVER))
            .cursor_pointer()
            .map(|this| match open {
                true => this.child(icon(IconName::FolderOpen, size::NAV_ICON, color::DIM)),
                false => this.child(minis_of(self.minis)),
            })
            .children(focus_mark(&focus, radius::SERVER, window))
            .when_some(handler, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            });
        let button = tipped(button, &element, wanted, window, cx);

        row(&self.id, height, self.chosen, self.mark)
            .when(self.dragged, |this| this.opacity(tokens::DRAGGED_OPACITY))
            .child(
                div()
                    .relative()
                    .w(size::SERVER_TILE)
                    .h(height)
                    .child(button),
            )
    }
}
