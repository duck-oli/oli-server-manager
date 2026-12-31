//! The servers and folders of a rail put in order: by dragging them, or with Alt and the
//! arrows. Both apps draw their tiles themselves and leave the rest to this.
//!
//! Dragging is done here rather than with `on_drag`, which begins at two
//! pixels and would make a press of a shaky hand move a server.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, ContentMask, Context, DispatchPhase, Div, Entity,
    FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, ScrollEvent, ScrollHandle,
    Styled as _, Subscription, Task, Window, anchored, base::ElementExt as _, canvas,
    component::WindowExt as _, deferred, div, fill, outline, point, prelude::FluentBuilder as _,
    px, size as extent,
};
use mcsm_core::layout::{Group, Item, Layout, LayoutChange};

use crate::{
    motion::{mix, reveal},
    tokens::{self, color, radius, size},
};

mod aim;

pub use aim::one_step;
use aim::{Aimed, Mark, aim, blocks, dropped, mark, square};

/// How often the row moves on while the mouse holds something near its end.
const SCROLL_EVERY: Duration = Duration::from_millis(16);

/// What the row keeps between two frames.
#[derive(Default)]
pub struct RowState {
    pub scroll: ScrollHandle,
    drawn: Rc<RefCell<Drawn>>,
    /// Kept by id, so that the focus stays on a tile that goes into a folder.
    focus: HashMap<String, FocusHandle>,
    press: Option<Press>,
    /// Set from the moment a press becomes a drag until it is let go: that
    /// release presses nothing.
    dragged: bool,
    /// The tile to bring into view once it is drawn.
    reveal: Option<String>,
    /// The tile the keyboard was on when the row was last drawn.
    reached: Option<String>,
    scrolling: Option<Task<()>>,
    /// The folder that is gone, and who gets its focus.
    handed_on: Option<(String, Vec<String>)>,
}

/// Where things were drawn last.
#[derive(Default)]
struct Drawn {
    rail: Bounds<Pixels>,
    /// The rows of the tiles, by the id of the server or folder.
    rows: HashMap<String, Bounds<Pixels>>,
    /// An open folder with all that is in it.
    folders: HashMap<String, Bounds<Pixels>>,
}

/// What the left button holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    Server(String),
    Folder(String),
}

impl Held {
    pub fn id(&self) -> &str {
        match self {
            Held::Server(id) | Held::Folder(id) => id,
        }
    }

    fn listed(&self, layout: &Layout) -> bool {
        match self {
            Held::Server(id) => layout.servers().contains(&id.as_str()),
            Held::Folder(id) => folder(layout, id).is_some(),
        }
    }
}

struct Press {
    what: Held,
    from: Point<Pixels>,
    /// Where the mouse is now.
    at: Point<Pixels>,
    stage: Stage,
    /// Takes Escape while it drags.
    escape: Option<Subscription>,
    /// Set by `--demo`: the mouse and the front window leave it as it is.
    pinned: bool,
    /// What the mark showed last.
    aimed: Option<Aimed>,
    /// The row was scrolled since it was aimed.
    scrolled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Pressed,
    Dragging,
    /// Nothing comes of it, but the button is still down.
    GivenUp,
}

/// The folder `id`.
pub fn folder<'a>(layout: &'a Layout, id: &str) -> Option<&'a Group> {
    layout.items.iter().find_map(|item| match item {
        Item::Group(group) if group.id == id => Some(group),
        _ => None,
    })
}

/// The folder the server `id` is in.
pub fn folder_of<'a>(layout: &'a Layout, id: &str) -> Option<&'a Group> {
    layout.items.iter().find_map(|item| match item {
        Item::Group(group) if group.servers.iter().any(|server| server == id) => Some(group),
        _ => None,
    })
}

/// The tiles that are drawn, in their order.
pub fn stops(layout: &Layout) -> Vec<&str> {
    stops_of(&layout.items)
}

fn stops_of(items: &[Item]) -> Vec<&str> {
    let mut all = Vec::new();
    for item in items {
        match item {
            Item::Server(id) => all.push(id.as_str()),
            Item::Group(group) => {
                all.push(&group.id);
                let inside = group.servers.iter().filter(|_| group.open);
                all.extend(inside.map(String::as_str));
            }
        }
    }
    all
}

/// The place of a folder: what is shown above and below it. It stays the same whatever
/// becomes of the servers in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    above: Vec<String>,
    below: Vec<String>,
}

impl Place {
    pub fn in_rail(layout: &Layout, folder: &str) -> Place {
        let is_it = |item: &Item| matches!(item, Item::Group(group) if group.id == folder);
        let Some(at) = layout.items.iter().position(is_it) else {
            return Place::default();
        };
        let ids = |items| stops_of(items).into_iter().map(Into::into).collect();
        Place {
            above: ids(&layout.items[..at]),
            below: ids(&layout.items[at + 1..]),
        }
    }

    /// On home, of which these are the parts: each with its folder and the servers of it
    /// that are shown.
    pub fn on_home(parts: &[HomePart], folder: &str) -> Place {
        let is_it = |(of, _): &HomePart| of.as_deref() == Some(folder);
        let Some(at) = parts.iter().position(is_it) else {
            return Place::default();
        };
        let ids = |parts: &[HomePart]| parts.iter().flat_map(|(_, ids)| ids.clone()).collect();
        Place {
            above: ids(&parts[..at]),
            below: ids(&parts[at + 1..]),
        }
    }
}

/// The id of the folder, if it is one, and the servers that are shown.
pub type HomePart = (Option<String>, Vec<String>);

/// Who gets the focus of a folder that is `gone`, the first that is still there: the
/// servers that were in it, then those next to its place, below and above.
pub fn heirs(place: &Place, gone: &Group) -> Vec<String> {
    let (above, below) = (&place.above, &place.below);
    let mut heirs = gone.servers.clone();
    for step in 0..above.len().max(below.len()) {
        heirs.extend(below.get(step).cloned());
        heirs.extend(above.iter().rev().nth(step).cloned());
    }
    heirs
}

/// The tile a server is seen at: its own, or that of the closed folder it is in.
pub fn tile_of<'a>(layout: &'a Layout, id: &'a str) -> &'a str {
    match folder_of(layout, id) {
        Some(group) if !group.open => &group.id,
        _ => id,
    }
}

/// A list that scrolls cuts at its edges, and the dot of a tile and the marks of the
/// focus and of a drag reach past the tile: the list gets that much room and gives it
/// back to the rail.
pub fn row_spill() -> Pixels {
    size::SERVER_DOT_PAST + size::SERVER_DOT_RING
}

impl RowState {
    /// The mouse moves without the button: it was let go where that was not
    /// heard of, and nothing of the press stays.
    fn let_go_unheard(&mut self, button: Option<MouseButton>) -> bool {
        let held = self.press.as_ref().is_some_and(|press| !press.pinned);
        let unheard = held && button != Some(MouseButton::Left);
        if unheard {
            (self.press, self.dragged, self.scrolling) = (None, false, None);
        }
        unheard
    }

    /// Gives the focus of a folder that is gone to the first of those that are to get it,
    /// before what is kept of the folder goes.
    pub fn hand_focus_on(&mut self, layout: &Layout, window: &mut Window, cx: &mut App) {
        let Some((gone, heirs)) = self.handed_on.take() else {
            return;
        };
        if self.focused(window) != Some(gone.as_str()) {
            return;
        }
        let drawn = stops(layout);
        if let Some(heir) = heirs.iter().find(|id| drawn.contains(&id.as_str())) {
            self.focus_of(heir, cx).focus(window, cx);
        }
    }

    /// What is kept by id goes with what it is of: a server or folder that is
    /// gone, and one of `others` that are drawn after them. A server in a closed folder
    /// is not drawn, so it has no place.
    pub fn forget(&mut self, layout: &Layout, others: &[String]) {
        let mut drawn: HashSet<&str> = others.iter().map(String::as_str).collect();
        let (mut open, mut hidden) = (HashSet::new(), HashSet::new());
        for item in &layout.items {
            match item {
                Item::Server(id) => {
                    drawn.insert(id);
                }
                Item::Group(group) => {
                    drawn.insert(&group.id);
                    let servers = group.servers.iter().map(String::as_str);
                    if group.open {
                        open.insert(group.id.as_str());
                        drawn.extend(servers);
                    } else {
                        hidden.extend(servers);
                    }
                }
            }
        }
        let listed = |id: &str| drawn.contains(id) || hidden.contains(id);
        self.focus.retain(|id, _| listed(id));
        let mut places = self.drawn.borrow_mut();
        places.rows.retain(|id, _| drawn.contains(id.as_str()));
        places.folders.retain(|id, _| open.contains(id.as_str()));
    }

    /// The focus of a tile, which stays its own wherever it goes.
    pub fn focus_of(&mut self, id: &str, cx: &mut App) -> FocusHandle {
        let focus = self.focus.entry(id.to_string());
        focus.or_insert_with(|| cx.focus_handle()).clone()
    }

    /// The tile that has the focus.
    pub fn focused(&self, window: &Window) -> Option<&str> {
        let mut tiles = self.focus.iter();
        tiles.find_map(|(id, focus)| focus.is_focused(window).then_some(id.as_str()))
    }

    /// Whether the thing held by `id` is being dragged, and whether anything is.
    pub fn dragging(&self, id: &str) -> (bool, bool) {
        let press = self.press.as_ref();
        let press = press.filter(|press| press.stage == Stage::Dragging);
        (
            press.is_some_and(|press| press.what.id() == id),
            press.is_some(),
        )
    }

    /// Whether this click is the release of a drag, which presses nothing.
    pub fn ends_a_drag(&self, event: &ClickEvent) -> bool {
        self.dragged && matches!(event, ClickEvent::Mouse(_))
    }

    /// Brings the tile into view once it is drawn.
    pub fn reveal(&mut self, id: &str) {
        self.reveal = Some(id.to_string());
    }

    /// Notes where the whole rail is.
    pub fn drawn_in(&self) -> impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static {
        let drawn = self.drawn.clone();
        move |bounds, _, _| drawn.borrow_mut().rail = bounds
    }

    /// Notes where the row of `id` is, for one that is not held.
    pub fn drawn_at(&self, id: &str) -> impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static {
        let (drawn, id) = (self.drawn.clone(), id.to_string());
        move |bounds, _, _| {
            drawn.borrow_mut().rows.insert(id.clone(), bounds);
        }
    }

    fn scroll_by(&self, step: Pixels) -> bool {
        let (offset, most) = (self.scroll.offset(), self.scroll.max_offset().y);
        let y = (offset.y + step).clamp(-most, px(0.));
        self.scroll.set_offset(point(offset.x, y));
        y != offset.y
    }

    /// The next frame aims anew, once the tiles have their new places.
    fn scrolled(&mut self) {
        if let Some(press) = self.press.as_mut() {
            press.scrolled = true;
        }
    }

    /// Which way the row has to move for the mouse near one of its ends: 1
    /// towards its beginning, -1 towards its end, or not at all.
    fn pull(&self) -> Option<f32> {
        let press = self.press.as_ref()?;
        if press.stage != Stage::Dragging || far(self.drawn.borrow().rail, press.at) {
            return None;
        }
        let view = self.scroll.bounds();
        if press.at.y < view.top() + size::DRAG_SCROLL_NEAR {
            Some(1.)
        } else if press.at.y > view.bottom() - size::DRAG_SCROLL_NEAR {
            Some(-1.)
        } else {
            None
        }
    }

    /// For `--demo`: scrolls an open folder to the top. `false` while it is not drawn.
    pub fn show_folder(&mut self, id: &str) -> bool {
        let Some(folder) = self.drawn.borrow().folders.get(id).copied() else {
            return false;
        };
        self.scroll_by(self.scroll.bounds().top() - folder.top());
        true
    }

    /// For `--demo`: has the server `held` dragged into or below `over`, for as long as
    /// the window stands. `false` while they are not drawn.
    pub fn show_drag(&mut self, held: &str, over: &str, into: bool) -> bool {
        let drawn = self.drawn.borrow();
        let (Some(from), Some(to)) = (drawn.rows.get(held), drawn.rows.get(over)) else {
            return false;
        };
        let (from, to) = (from.center(), square(*to));
        drop(drawn);
        // To the right of the middle, so that the mark shows beside the copy.
        let across = to.center().x + size::SERVER_TILE / 2.;
        let down = match into {
            true => to.center().y,
            false => to.bottom() - size::DROP_BAR_BELOW,
        };
        self.press = Some(Press {
            what: Held::Server(held.to_string()),
            from,
            at: point(across, down),
            stage: Stage::Dragging,
            escape: None,
            pinned: true,
            aimed: None,
            scrolled: true,
        });
        true
    }
}

/// The view that draws the row.
pub trait ServerRow: Sized + 'static {
    fn row(&self) -> &RowState;
    fn row_mut(&mut self) -> &mut RowState;
    /// The order as it is shown.
    fn layout<'a>(&self, cx: &'a App) -> &'a Layout;
    /// Changes it, at once on the screen.
    fn change_layout(&mut self, change: LayoutChange, cx: &mut Context<Self>);
    /// The copy of what is dragged.
    fn ghost(&self, held: &Held, cx: &App) -> Option<Div>;
    /// Done once all has its place.
    fn placed(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    /// Applies `change` if it changes what is shown now.
    fn change_if_it_moves(&mut self, change: LayoutChange, cx: &mut Context<Self>) -> bool {
        let moves = self.layout(cx).clone().apply(&change);
        if moves {
            self.change_layout(change, cx);
        }
        moves
    }

    /// A folder that is drawn `open` or closed is pressed.
    fn press_folder(&mut self, id: &str, open: bool, event: &ClickEvent, cx: &mut Context<Self>) {
        if self.row().ends_a_drag(event) {
            return;
        }
        let change = LayoutChange::Open {
            group: id.to_string(),
            open: !open,
        };
        self.change_if_it_moves(change, cx);
    }

    /// The folder is no more. Where its tile has the focus, that goes on in the next frame,
    /// see [`heirs`].
    fn folder_went(&mut self, gone: &Group, place: &Place, cx: &mut Context<Self>) {
        self.row_mut().handed_on = Some((gone.id.clone(), heirs(place, gone)));
        cx.notify();
    }

    /// A row that the left button takes hold of, and Alt with an arrow moves.
    fn held_row(&self, held: Held, child: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let placed = self.row().drawn_at(held.id());
        let (taken, moved) = (held.clone(), held);
        div()
            .flex_none()
            .on_prepaint(placed)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, _| {
                    take_hold(view, taken.clone(), event.position);
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                let held = event.keystroke.modifiers;
                let alt = held.alt && !held.control && !held.shift && !held.platform;
                let up = match event.keystroke.key.as_str() {
                    "up" if alt => true,
                    "down" if alt => false,
                    _ => return,
                };
                cx.stop_propagation();
                step(view, &moved, up, cx);
            }))
            .child(child)
    }

    /// A folder: its own row, and below it those of its servers, as much of them as
    /// `opened` says.
    fn folder_box(
        &self,
        group: &Group,
        opened: f32,
        head: impl IntoElement,
        servers: Vec<AnyElement>,
    ) -> AnyElement {
        let inside = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(size::FOLDER_GAP)
            .children(servers);
        let inside = reveal(
            format!("folder-inside-{}", group.id),
            group.open.then_some(()),
            move |(), _, _| inside,
        )
        .gap(size::FOLDER_GAP);
        let (drawn, id, open) = (self.row().drawn.clone(), group.id.clone(), group.open);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .w(size::SERVER_TILE + size::FOLDER_PAD * 2.)
            .pt(size::FOLDER_PAD * opened)
            .px(size::FOLDER_PAD)
            .pb(size::FOLDER_PAD_BOTTOM * opened)
            .gap(size::FOLDER_GAP)
            .rounded(radius::FOLDER)
            .when(opened > 0., |this| {
                this.bg(mix(color::RAIL, color::RAISED, opened))
            })
            .on_prepaint(move |bounds, _, _| {
                if open {
                    drawn.borrow_mut().folders.insert(id.clone(), bounds);
                }
            })
            .child(head)
            .child(inside)
            .into_any_element()
    }

    /// A drag of what is not listed any more is over.
    fn forget_what_is_gone(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout(cx);
        let gone = self.row().press.as_ref();
        if gone.is_some_and(|press| !press.what.listed(layout)) {
            self.give_up_drag(cx);
        }
    }

    /// Nothing comes of what is held.
    fn give_up_drag(&mut self, cx: &mut Context<Self>) {
        let row = self.row_mut();
        let Some(press) = row.press.as_mut() else {
            return;
        };
        if press.pinned || press.stage == Stage::GivenUp {
            return;
        }
        press.stage = Stage::GivenUp;
        press.escape = None;
        row.scrolling = None;
        cx.notify();
    }

    /// What lies over the row: what hears the mouse, the marks of a drag and
    /// the copy that follows the mouse.
    fn drag_layer(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let view = cx.entity();
        let layer = canvas(
            move |_, window, cx| {
                view.update(cx, |view, cx| {
                    bring_into_view(view, window, cx);
                    view.placed(window, cx);
                    let press = view.row().press.as_ref();
                    if press.is_some_and(|press| press.scrolled) {
                        aim_again(view, cx);
                    }
                });
                view
            },
            |_, view, window, _| listen(&view, window),
        )
        .absolute()
        .size_0()
        .into_any_element();

        let mut layers = vec![layer];
        let press = self.row().press.as_ref();
        let Some(press) = press.filter(|press| press.stage == Stage::Dragging) else {
            return layers;
        };
        let half = size::SERVER_TILE / 2.;
        let at = point(press.at.x - half, press.at.y - half);
        if let Some(ghost) = self.ghost(&press.what, cx) {
            let ghost = div().opacity(tokens::GHOST_OPACITY).child(ghost);
            layers.push(deferred(anchored().position(at).child(ghost)).into_any_element());
        }
        // Over the copy, which would hide the mark it stands on.
        let view = cx.entity();
        let marks = canvas(
            move |_, _, cx| {
                let view = view.read(cx);
                let press = view.row().press.as_ref();
                let mark = press.and_then(|press| mark_of(view, press, cx));
                (mark, view.row().scroll.bounds())
            },
            |_, (mark, view), window, _| {
                // Cut where the list ends above and below, but not at its sides.
                let wide = window.viewport_size().width;
                let shown = extent(wide, view.size.height);
                let bounds = Bounds::new(point(px(0.), view.top()), shown);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint_mark(mark, window)
                });
            },
        )
        .absolute()
        .size_0();
        layers.push(deferred(marks).with_priority(1).into_any_element());
        layers
    }
}

fn step<V: ServerRow>(view: &mut V, held: &Held, up: bool, cx: &mut Context<V>) {
    let Some(change) = one_step(view.layout(cx), held, up) else {
        return;
    };
    if view.change_if_it_moves(change, cx) {
        view.row_mut().reveal(held.id());
    }
}

fn take_hold<V: ServerRow>(view: &mut V, what: Held, at: Point<Pixels>) {
    let row = view.row_mut();
    // A row is as wide as the rail, the tile in it is not.
    let on_tile = row.drawn.borrow().rows.get(what.id()).is_some_and(|row| {
        let tile = square(*row);
        at.x >= tile.left() && at.x < tile.right()
    });
    if !on_tile {
        return;
    }
    row.dragged = false;
    row.press = Some(Press {
        what,
        from: at,
        at,
        stage: Stage::Pressed,
        escape: None,
        pinned: false,
        aimed: None,
        scrolled: false,
    });
}

fn pointer_moved<V: ServerRow>(view: &mut V, event: &MouseMoveEvent, cx: &mut Context<V>) {
    let row = view.row_mut();
    if row.let_go_unheard(event.pressed_button) {
        cx.notify();
        return;
    }
    let Some(press) = row.press.as_mut() else {
        return;
    };
    if press.pinned || press.stage == Stage::GivenUp {
        return;
    }
    press.at = event.position;
    if press.stage == Stage::Pressed {
        let moved = (press.at - press.from).magnitude();
        if moved <= f64::from(f32::from(size::DRAG_START)) {
            return;
        }
        press.stage = Stage::Dragging;
        let view = cx.entity().downgrade();
        press.escape = Some(cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                let _ = view.update(cx, |view, cx| view.give_up_drag(cx));
            }
        }));
        row.dragged = true;
    }
    aim_again(view, cx);
    scroll_near_an_end(view, cx);
    cx.notify();
}

fn pointer_released<V: ServerRow>(
    view: &mut V,
    at: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    // It can be let go elsewhere than where the mouse was heard of last. Where it is not,
    // what was aimed at stays, also if the list changed.
    let press = view.row_mut().press.as_mut();
    if let Some(press) = press.filter(|press| !press.pinned && press.at != at) {
        press.at = at;
        aim_again(view, cx);
    }
    let row = view.row_mut();
    let Some(press) = row.press.take() else {
        return;
    };
    row.scrolling = None;
    if row.dragged {
        // The click of this release comes first.
        let view = cx.entity();
        window.defer(cx, move |_, cx| {
            view.update(cx, |view, _| view.row_mut().dragged = false);
        });
        cx.notify();
    }
    // A question that came meanwhile is answered first.
    if press.stage != Stage::Dragging || window.has_active_dialog(cx) {
        return;
    }
    let spot = press.aimed.as_ref();
    let spot = spot.and_then(|aimed| aimed.spot(view.layout(cx)));
    // Only what has its mark on the screen is done.
    let spot = spot.filter(|_| mark_of(view, &press, cx).is_some());
    let Some(spot) = spot.cloned() else {
        return;
    };
    view.change_if_it_moves(dropped(&press.what, spot), cx);
}

/// Looks at what the mouse is over: nothing, far from the row. Only when
/// the mouse moves or the row is scrolled, not when the list changes.
fn aim_again<V: ServerRow>(view: &mut V, cx: &App) {
    let layout = view.layout(cx);
    let row = view.row_mut();
    let Some(press) = row.press.as_mut() else {
        return;
    };
    if press.stage != Stage::Dragging {
        return;
    }
    let drawn = row.drawn.borrow();
    let spot = (!far(drawn.rail, press.at)).then(|| {
        let blocks = blocks(layout, &drawn, row.scroll.bounds());
        aim(&blocks, &press.what, press.at.y)
    });
    press.aimed = spot.flatten().and_then(|spot| Aimed::new(layout, spot));
    press.scrolled = false;
}

/// The mark of what was aimed at, where that is drawn now, if any of it
/// is within the list. The painting and the drop both go by this.
fn mark_of<V: ServerRow>(view: &V, press: &Press, cx: &App) -> Option<Mark> {
    let layout = view.layout(cx);
    let spot = press.aimed.as_ref()?.spot(layout)?;
    let drawn = view.row().drawn.borrow();
    let seen = view.row().scroll.bounds();
    mark(&blocks(layout, &drawn, seen), spot).filter(|mark| mark.bounds().intersects(&seen))
}

fn scroll_near_an_end<V: ServerRow>(view: &mut V, cx: &mut Context<V>) {
    let row = view.row_mut();
    if row.pull().is_none() {
        row.scrolling = None;
        return;
    }
    if row.scrolling.is_some() {
        return;
    }
    row.scrolling = Some(cx.spawn(async move |view, cx| {
        loop {
            cx.background_executor().timer(SCROLL_EVERY).await;
            let on = view.update(cx, |view, cx| scroll_on(view, cx));
            if !on.unwrap_or(false) {
                break;
            }
        }
    }));
}

/// Moves the row on by a step. `false` once there is nothing left to do.
fn scroll_on<V: ServerRow>(view: &mut V, cx: &mut Context<V>) -> bool {
    let row = view.row_mut();
    let pull = row.pull();
    let moved = pull.is_some_and(|way| row.scroll_by(size::DRAG_SCROLL_STEP * way));
    if moved {
        row.scrolled();
        cx.notify();
    } else {
        row.scrolling = None;
    }
    moved
}

/// Brings the tile into view that the keyboard reached or moved.
fn bring_into_view<V: ServerRow>(view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let row = view.row_mut();
    let reached = row.focused(window).map(str::to_string);
    if reached != row.reached && window.last_input_was_keyboard() {
        row.reveal = reached.clone();
    }
    row.reached = reached;
    let Some(id) = row.reveal.take() else {
        return;
    };
    let Some(tile) = row.drawn.borrow().rows.get(&id).copied() else {
        return;
    };
    let seen = row.scroll.bounds();
    // With the room that the marks around the tile take.
    let above = seen.top() - (tile.top() - row_spill());
    let below = tile.bottom() + row_spill() - seen.bottom();
    let step = if above > px(0.) {
        above
    } else if below > px(0.) {
        -below
    } else {
        return;
    };
    if row.scroll_by(step) {
        window.defer(cx, |window, _| window.refresh());
    }
}

/// Whether the mouse is so far from the row that a drop there is none.
fn far(rail: Bounds<Pixels>, at: Point<Pixels>) -> bool {
    let across = (rail.left() - at.x).max(at.x - rail.right());
    let down = (rail.top() - at.y).max(at.y - rail.bottom());
    across.max(down) > size::DRAG_GIVE_UP
}

/// The mouse is heard wherever it is, for as long as the frame stands.
fn listen<V: ServerRow>(view: &Entity<V>, window: &mut Window) {
    let moved = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            moved.update(cx, |view, cx| pointer_moved(view, event, cx));
        }
    });
    let released = view.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
            released.update(cx, |view, cx| {
                pointer_released(view, event.position, window, cx)
            });
        }
    });
    let scrolled = view.clone();
    window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            scrolled.update(cx, |view, _| view.row_mut().scrolled());
        }
    });
    let other = view.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture && event.button != MouseButton::Left {
            other.update(cx, |view, cx| view.give_up_drag(cx));
        }
    });
}

fn paint_mark(mark: Option<Mark>, window: &mut Window) {
    let Some(mark) = mark else {
        return;
    };
    let shown = mark.bounds();
    match mark {
        Mark::Bar(_) => {
            window.paint_quad(fill(shown, color::BAR).corner_radii(radius::DROP_BAR));
        }
        Mark::Around(_) => {
            let outside = size::DROP_GAP + size::DROP_LINE;
            let line = outline(shown, color::BAR, gpui_kit::BorderStyle::Solid)
                .border_widths(size::DROP_LINE)
                .corner_radii(radius::SERVER + outside);
            window.paint_quad(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[test]
    fn a_release_that_was_not_heard_is_noticed_also_after_a_drag_was_given_up() {
        let mut rail = RowState {
            press: Some(Press {
                what: Held::Server("a".to_string()),
                from: Point::default(),
                at: Point::default(),
                stage: Stage::GivenUp,
                escape: None,
                pinned: false,
                aimed: None,
                scrolled: false,
            }),
            dragged: true,
            ..RowState::default()
        };
        assert!(!rail.let_go_unheard(Some(MouseButton::Left)));
        assert!(rail.press.is_some());
        assert!(rail.let_go_unheard(None));
        assert!(rail.press.is_none() && !rail.dragged);
    }

    #[gpui_kit::test]
    fn what_is_kept_by_id_goes_with_what_it_is_of(cx: &mut TestAppContext) {
        let group = |id: &str, open, server: &str| {
            Item::Group(Group {
                id: id.to_string(),
                name: id.to_string(),
                open,
                servers: vec![server.to_string()],
            })
        };
        let layout = Layout {
            items: vec![
                Item::Server("a".to_string()),
                group("open", true, "b"),
                group("closed", false, "c"),
            ],
        };
        let all = ["a", "b", "c", "open", "closed", "job-1", "job-2", "gone"];
        let mut rail = RowState::default();
        for id in all {
            let focus = cx.update(|cx| cx.focus_handle());
            rail.focus.insert(id.to_string(), focus);
            let mut drawn = rail.drawn.borrow_mut();
            drawn.rows.insert(id.to_string(), Bounds::default());
            drawn.folders.insert(id.to_string(), Bounds::default());
        }
        rail.forget(&layout, &["job-1".to_string()]);

        let sorted = |ids: Vec<&String>| {
            let mut ids: Vec<_> = ids.into_iter().map(String::as_str).collect();
            ids.sort_unstable();
            ids.join(" ")
        };
        assert_eq!(
            sorted(rail.focus.keys().collect()),
            "a b c closed job-1 open"
        );
        // Of a closed folder only itself is drawn.
        let drawn = rail.drawn.borrow();
        assert_eq!(sorted(drawn.rows.keys().collect()), "a b closed job-1 open");
        assert_eq!(sorted(drawn.folders.keys().collect()), "open");
    }

    #[test]
    fn the_focus_of_a_folder_goes_to_what_was_in_it_and_then_to_what_is_next_to_it() {
        let ids = |all: &str| -> Vec<String> { all.split(' ').map(Into::into).collect() };
        let gone = Group {
            id: "g".into(),
            name: "폴더".into(),
            open: true,
            servers: ids("x y"),
        };
        let folder = |open| {
            Item::Group(Group {
                open,
                ..gone.clone()
            })
        };
        let alone = |all: &str| ids(all).into_iter().map(Item::Server).collect::<Vec<_>>();
        for open in [true, false] {
            let mut items = alone("a b c d e");
            items.insert(2, folder(open));
            let place = Place::in_rail(&Layout { items }, "g");
            assert_eq!(heirs(&place, &gone), ids("x y c b d a e"), "{open}");
        }
        // Whatever of it is shown there, also if that is in it no more.
        for shown in [vec![], ids("y"), ids("z")] {
            let parts = [
                (None, ids("a")),
                (Some("other".to_string()), ids("b")),
                (Some("g".to_string()), shown),
                (None, ids("c d e")),
            ];
            let place = Place::on_home(&parts, "g");
            assert_eq!(heirs(&place, &gone), ids("x y c b d a e"));
        }
        for (items, all) in [("a b g", "x y b a"), ("g a", "x y a"), ("a", "x y")] {
            let items = ids(items).into_iter().map(|id| match &*id {
                "g" => folder(true),
                _ => Item::Server(id),
            });
            let items = items.collect();
            let place = Place::in_rail(&Layout { items }, "g");
            assert_eq!(heirs(&place, &gone), ids(all));
        }
    }
}
