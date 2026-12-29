//! What opens a menu of something: the right button on it, and the keyboard.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    AnyElement, App, Bounds, ElementId, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, Point, RenderOnce, SharedString, Styled as _, Window,
    base::ElementExt as _, div, point, prelude::FluentBuilder as _,
};

use crate::tokens::size;

/// Where the menu goes, and what it is about.
#[derive(Debug, Clone, Copy)]
pub struct MenuAt {
    /// The corner of the menu.
    pub at: Point<Pixels>,
    /// The row or tile, beside which a field of its name goes.
    pub of: Bounds<Pixels>,
}

/// Where the menu goes that was asked for with the keyboard.
#[derive(Debug, Clone, Copy)]
pub enum Side {
    /// Under the right end of a row.
    Below,
    /// Right of a tile.
    Beside,
}

impl Side {
    fn place(self, of: Bounds<Pixels>) -> Point<Pixels> {
        match self {
            Side::Below => point(of.right() - size::CONTEXT_MENU, of.bottom()),
            Side::Beside => point(of.right(), of.top()),
        }
    }
}

/// The menu key, or Shift+F10.
pub fn asks_for_menu(event: &KeyDownEvent) -> bool {
    let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
    match key {
        "menu" => !held.modified(),
        "f10" => held.shift && !held.control && !held.alt && !held.platform,
        _ => false,
    }
}

/// Opens a menu, or something else at that place.
pub type Open = Rc<dyn Fn(MenuAt, &mut Window, &mut App)>;

/// What opens a menu: the right button on it, and the menu key or Shift+F10
/// while the focus is in it.
#[derive(IntoElement)]
pub struct MenuArea {
    key: SharedString,
    child: AnyElement,
    side: Side,
    open: Open,
    /// Done once it has its place, for `--demo`.
    demo: Option<Open>,
    full: bool,
}

/// Around `child`: `open` opens its menu.
pub fn menu_area(
    key: impl Into<SharedString>,
    side: Side,
    child: impl IntoElement,
    open: impl Fn(MenuAt, &mut Window, &mut App) + 'static,
) -> MenuArea {
    MenuArea {
        key: key.into(),
        child: child.into_any_element(),
        side,
        open: Rc::new(open),
        demo: None,
        full: false,
    }
}

impl MenuArea {
    /// As wide as what it is in.
    pub fn full(mut self) -> Self {
        self.full = true;
        self
    }

    /// Does this once it has its place.
    pub fn demo(mut self, demo: Option<Open>) -> Self {
        self.demo = demo;
        self
    }
}

impl RenderOnce for MenuArea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ElementId::from(self.key);
        let bounds = window
            .use_keyed_state((key.clone(), "bounds"), cx, |_, _| {
                Rc::new(Cell::new(Bounds::default()))
            })
            .read(cx)
            .clone();
        let shown = window.use_keyed_state((key, "shown"), cx, |_, _| false);
        let demo = self.demo.filter(|_| !*shown.read(cx));
        let (open, keys, side) = (self.open.clone(), self.open, self.side);
        let (by_mouse, by_key) = (bounds.clone(), bounds.clone());
        div()
            .relative()
            .flex_none()
            .when(self.full, |this| this.w_full())
            .on_prepaint(move |of, window, cx| {
                bounds.set(of);
                if let Some(demo) = demo {
                    shown.update(cx, |shown, _| *shown = true);
                    let at = MenuAt {
                        at: side.place(of),
                        of,
                    };
                    window.defer(cx, move |window, cx| demo(at, window, cx));
                }
            })
            .on_mouse_up(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let of = by_mouse.get();
                open(
                    MenuAt {
                        at: event.position,
                        of,
                    },
                    window,
                    cx,
                );
            })
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if asks_for_menu(event) {
                    cx.stop_propagation();
                    let of = by_key.get();
                    keys(
                        MenuAt {
                            at: side.place(of),
                            of,
                        },
                        window,
                        cx,
                    );
                }
            })
            .child(self.child)
    }
}
