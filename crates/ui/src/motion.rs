//! How things come, go and move, by the section 움직임 of `DESIGN.md`.
//!
//! The kit keeps the time of a value ([`transition`], [`TransitionState`]);
//! this adds what the screens need of it: a part that opens and closes in a
//! column ([`reveal`]), the mark of what is chosen ([`glide`]), and content
//! that takes the place of other content ([`arriving`]).
//!
//! With the animations of Windows off each of them is at its end in the same
//! frame. None asks for a frame while nothing moves.

use std::{
    cell::Cell,
    collections::HashMap,
    hash::Hash,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Corners, Element, ElementId, Entity,
    FocusHandle, Global, GlobalElementId, InspectorElementId, InteractiveElement as _, IntoElement,
    LayoutId, ParentElement as _, Pixels, Point, Position, RenderOnce, Rgba, SharedString, Style,
    Styled, TestSupportExt as _, WeakFocusHandle, Window, anchored,
    base::{
        Easing, ElementExt as _, TOP_PRIORITY, Transition, TransitionState,
        motion::Interpolate as _, transition,
    },
    deferred, div, fill, point,
    prelude::FluentBuilder as _,
    px, relative, size as extent,
};

use crate::tokens::{color, motion};

pub(crate) fn slowing() -> Easing {
    let (x1, y1, x2, y2) = motion::SLOWING;
    Easing::cubic_bezier(x1, y1, x2, y2).unwrap_or(Easing::EaseOut)
}

/// For what comes (`shown`), or goes, which is quicker.
pub(crate) fn coming(shown: bool) -> Transition {
    let length = if shown { motion::ENTER } else { motion::LEAVE };
    Transition::new(length).easing(slowing())
}

/// How much there is of something that comes when it is `there`, and goes.
pub fn coming_or_going(
    id: impl Into<ElementId>,
    there: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let target = if there { 1. } else { 0. };
    transition((id.into(), "coming"), target, coming(there), window, cx)
}

/// How much of `on` is there, from 0 to 1, for a colour that turns with it.
pub fn turn(id: impl Into<ElementId>, on: bool, window: &mut Window, cx: &mut App) -> f32 {
    let target = if on { 1. } else { 0. };
    let policy = Transition::new(motion::QUICK).easing(slowing());
    transition((id.into(), "turn"), target, policy, window, cx)
}

/// `off` that has become `on` by `part`.
pub fn mix(off: Rgba, on: Rgba, part: f32) -> Rgba {
    if part >= 1. {
        return on;
    }
    if part <= 0. {
        return off;
    }
    let of = |off: f32, on: f32| off + (on - off) * part;
    Rgba {
        r: of(off.r, on.r),
        g: of(off.g, on.g),
        b: of(off.b, on.b),
        a: of(off.a, on.a),
    }
}

/// How far something is on its way, from 0 to 1. Asks for the next frame until
/// it is there.
pub(crate) fn way(since: Instant, window: &Window, cx: &App) -> f32 {
    if cx.reduce_motion() {
        return 1.;
    }
    let passed = cx.background_executor().now() - since;
    if passed >= motion::MOVE {
        return 1.;
    }
    window.request_animation_frame();
    slowing().sample(passed.as_secs_f32() / motion::MOVE.as_secs_f32())
}

pub trait Rise: Styled {
    /// There by `part`: that much to be seen, and the rest of `from` away from
    /// its place, below it if `from` is more than nothing. At 1 it is as if
    /// this was never called.
    fn risen(self, part: f32, from: Pixels) -> Self {
        if part >= 1. {
            return self;
        }
        self.relative().top(from * (1. - part)).opacity(part)
    }
}

impl<T: Styled> Rise for T {}

// Content in the place of other content

struct Arrived<K> {
    what: K,
    since: Option<Instant>,
}

/// How much there is of the content of a place that shows now this and now
/// that, such as a page or what is below a row of tabs: begins anew whenever
/// `what` is another. What is there with the place itself stands at once. Give
/// it to [`Rise::risen`] with [`ARRIVE`].
///
/// [`ARRIVE`]: crate::tokens::size::ARRIVE
pub fn arriving<K: PartialEq + Clone + 'static>(
    id: impl Into<ElementId>,
    what: K,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let state = window.use_keyed_state((id.into(), "arrived"), cx, |_, _| Arrived {
        what: what.clone(),
        since: None,
    });
    // Without animations it is over at once, and for good: also if they are
    // turned on again now.
    let now = (!cx.reduce_motion()).then(|| cx.background_executor().now());
    if state.read(cx).what != what {
        state.update(cx, |state, _| *state = Arrived { what, since: now });
    } else if now.is_none() {
        state.update(cx, |state, _| state.since = None);
    }
    let since = state.read(cx).since;
    since.map_or(1., |since| way(since, window, cx))
}

struct Listed<K> {
    /// Of which list they are.
    of: SharedString,
    since: HashMap<K, Option<Instant>>,
}

/// How much there is of each line of a list, by its key: a line that is new in
/// it fades in, while those that came with the list stand. `of` says which list
/// it is; those of another one stand at once too. Not for a long list, whose
/// lines are only drawn where they are seen.
pub fn newcomers<K: Eq + Hash + Clone + 'static>(
    id: impl Into<ElementId>,
    of: impl Into<SharedString>,
    keys: impl IntoIterator<Item = K>,
    window: &mut Window,
    cx: &mut App,
) -> HashMap<K, f32> {
    let of = of.into();
    let now = (!cx.reduce_motion()).then(|| cx.background_executor().now());
    let first = Cell::new(false);
    let listed = window.use_keyed_state((id.into(), "listed"), cx, |_, _| {
        first.set(true);
        Listed {
            of: of.clone(),
            since: HashMap::new(),
        }
    });
    let since = listed.update(cx, |listed, _| {
        let stands = first.get() || listed.of != of;
        let mut since: HashMap<K, Option<Instant>> = HashMap::new();
        for key in keys {
            let came = listed.since.get(&key).copied();
            let came = came.map(|came| came.filter(|_| now.is_some()));
            let came = came.unwrap_or(now.filter(|_| !stands));
            since.insert(key, came);
        }
        (listed.of, listed.since) = (of, since.clone());
        since
    });
    let part = |since: Option<Instant>| since.map_or(1., |since| way(since, window, cx));
    since
        .into_iter()
        .map(|(key, came)| (key, part(came)))
        .collect()
}

/// The same inside of a page of `of`, such as a server: with another one the
/// page around it arrives, so this stands.
pub fn arriving_in<O, K>(
    id: impl Into<ElementId>,
    of: O,
    what: K,
    window: &mut Window,
    cx: &mut App,
) -> f32
where
    O: PartialEq + 'static,
    K: PartialEq + Clone + 'static,
{
    let id = id.into();
    let kept = window.use_keyed_state((id.clone(), "of"), cx, |_, _| (None::<O>, 0usize));
    let turn = kept.update(cx, |(before, turn), _| {
        if before.as_ref() != Some(&of) {
            (*before, *turn) = (Some(of), *turn + 1);
        }
        *turn
    });
    arriving((id, turn.to_string()), what, window, cx)
}

// The keyboard in what goes

/// The parts of the screen that are not there any more, whether or not they are
/// still seen.
#[derive(Default)]
struct Gone(Vec<WeakFocusHandle>);

impl Global for Gone {}

/// Keeps the keyboard out of a part of the screen from the first frame that it
/// goes in. What is painted is in the order of Tab, so Tab is sent on from
/// there before the next key is heard.
pub(crate) struct Keys {
    part: FocusHandle,
    /// What had the focus when it opened, which is what opened it.
    before: Option<WeakFocusHandle>,
    gone: bool,
}

impl Keys {
    pub(crate) fn new(cx: &App) -> Keys {
        Keys {
            part: cx.focus_handle(),
            before: None,
            gone: false,
        }
    }

    /// To be asked whenever the part is drawn, and in the frame after it.
    pub(crate) fn follow(&mut self, there: bool, window: &mut Window, cx: &mut App) {
        let inside = self.part.contains_focused(window, cx);
        if there {
            if std::mem::take(&mut self.gone) {
                let part = self.part.downgrade();
                cx.default_global::<Gone>().0.retain(|gone| *gone != part);
                self.before = window.focused(cx).map(|focus| focus.downgrade());
            }
            return;
        }
        let first = !std::mem::replace(&mut self.gone, true);
        if first {
            let gone = &mut cx.default_global::<Gone>().0;
            gone.retain(|gone| gone.upgrade().is_some());
            gone.push(self.part.downgrade());
        }
        if !inside {
            return;
        }
        let back = first || window.modifiers().shift;
        if first {
            let before = self.before.take().and_then(|before| before.upgrade());
            match before.filter(|before| before.is_rendered(window)) {
                Some(before) => before.focus(window, cx),
                // The page or the dialog hears of it and says where to.
                None => window.blur(cx),
            }
        }
        // Several can go at once.
        let mut passed = Vec::new();
        while is_in_what_goes(window, cx) {
            let at = window.focused(cx);
            if passed.contains(&at) {
                window.blur(cx);
                break;
            }
            passed.push(at);
            if back {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
        }
        // What was drawn before this does not show it yet.
        window.defer(cx, |window, _| window.refresh());
    }
}

fn is_in_what_goes(window: &Window, cx: &App) -> bool {
    let gone = cx.try_global::<Gone>();
    gone.is_some_and(|gone| {
        let mut parts = gone.0.iter().filter_map(WeakFocusHandle::upgrade);
        parts.any(|part| part.contains_focused(window, cx))
    })
}

/// `child`, a part of the screen that is still seen for a moment when it is not
/// `there` any more: then the mouse goes through it, no key reaches it, and the
/// focus goes to what opened it.
pub fn usable(
    id: impl Into<ElementId>,
    there: bool,
    child: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    // It is kept from when it opens.
    let keys = window.use_keyed_state((id.into(), "keys"), cx, |_, cx| Keys {
        gone: true,
        ..Keys::new(cx)
    });
    let part = keys.update(cx, |keys, cx| {
        keys.follow(there, window, cx);
        keys.part.clone()
    });
    Part {
        child: child.into_any_element(),
        cut: false,
        untouched: !there,
        part,
    }
}

// A part of a column that comes and goes

/// What a [`Reveal`] keeps from frame to frame.
struct Kept<T> {
    /// What it showed last, which it goes on showing while it closes.
    last: Option<T>,
    height: Rc<Cell<Pixels>>,
    keys: Keys,
}

type Build<T> = Box<dyn FnOnce(T, &mut Window, &mut App) -> AnyElement>;

#[derive(IntoElement)]
pub struct Reveal<T: Clone + 'static> {
    id: ElementId,
    shown: Option<T>,
    build: Build<T>,
    gap: Pixels,
    /// Whether it is seen going.
    closes: bool,
    came_by_itself: bool,
    born: bool,
    measured: bool,
}

/// A part of a column that is there because of a choice, or not: its height
/// opens and closes and it fades, so that what is below glides. `shown` is what
/// it is made of; it closes with the last there was. Put it in the column
/// always, also while there is nothing to show: then it takes no place and is
/// not in the tree. What is there with the page stands at once.
///
/// While it closes nothing in it can be pressed or keep the focus, and the
/// mouse goes through it.
pub fn reveal<T: Clone + 'static, E: IntoElement>(
    id: impl Into<ElementId>,
    shown: Option<T>,
    build: impl FnOnce(T, &mut Window, &mut App) -> E + 'static,
) -> Reveal<T> {
    Reveal {
        id: id.into(),
        shown,
        build: Box::new(move |shown, window, cx| build(shown, window, cx).into_any_element()),
        gap: Pixels::ZERO,
        closes: true,
        came_by_itself: false,
        born: false,
        measured: false,
    }
}

/// [`reveal`] for a part that is drawn already, and cannot be drawn once more
/// when it is over: it opens, and goes at once.
pub fn reveal_drawn(id: impl Into<ElementId>, part: Option<impl IntoElement>) -> Reveal<()> {
    let part = part.map(IntoElement::into_any_element);
    let shown = part.is_some().then_some(());
    let mut part = reveal(id, shown, move |(), _, _| {
        part.unwrap_or_else(|| gpui_kit::Empty.into_any_element())
    });
    part.closes = false;
    part
}

impl<T: Clone + 'static> Reveal<T> {
    /// The gap of the column it stands in, which opens and closes with it.
    pub fn gap(mut self, gap: Pixels) -> Self {
        self.gap = gap;
        self
    }

    /// What it shows was not there when the column was drawn last, though this
    /// part of it was not drawn yet either: it opens as one that was.
    pub fn born(mut self, born: bool) -> Self {
        self.born = born;
        self
    }

    /// Lets a test find the part by its id, to measure how far it is open.
    /// Not where something in it has the same id.
    pub fn measured(mut self) -> Self {
        self.measured = true;
        self
    }

    /// Nothing opened it, so a focus in it is lost when it goes: for a page that
    /// says itself where such a focus is to go.
    pub fn came_by_itself(mut self) -> Self {
        self.came_by_itself = true;
        self
    }
}

impl<T: Clone + 'static> RenderOnce for Reveal<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let open = self.shown.is_some();
        let new = Cell::new(false);
        let kept = window.use_keyed_state((self.id.clone(), "kept"), cx, |_, cx| {
            new.set(true);
            Kept {
                last: None,
                height: Rc::default(),
                keys: Keys::new(cx),
            }
        });
        if new.get() && self.born {
            // From nothing, from where it goes on in this frame.
            coming_or_going(self.id.clone(), false, window, cx);
        }
        let part = if open || self.closes {
            coming_or_going(self.id.clone(), open, window, cx)
        } else {
            // Nothing of it is seen going, so there is no way out to run.
            let at_once = Transition::new(Duration::ZERO);
            transition((self.id.clone(), "coming"), 0., at_once, window, cx)
        };
        let gone = !open && (part <= 0. || !self.closes);
        let (last, height, keys) = kept.update(cx, |kept, cx| {
            kept.keys.follow(open, window, cx);
            if self.came_by_itself {
                kept.keys.before = None;
            }
            if open || gone {
                kept.last = self.shown;
            }
            (
                kept.last.clone(),
                kept.height.clone(),
                kept.keys.part.clone(),
            )
        });
        let Some(last) = last else {
            // Out of the column, so that it has no gap, but inside of its
            // padding: what is not laid out at all counts as being at the
            // corner of the column, which would then scroll by its padding.
            return div().absolute().into_any_element();
        };
        let content = (self.build)(last, window, cx);
        // The same elements in the same places from its first frame to its
        // last, so that what is inside keeps its state.
        let still = part >= 1. && open;
        let measured = height.clone();
        let inside = div()
            .flex()
            .flex_col()
            .flex_none()
            .on_prepaint(move |bounds, _, _| {
                // It closes from the height it had.
                if open {
                    measured.set(bounds.size.height);
                }
            })
            .child(content);
        // Columns, so that the margins of what is in them stay theirs.
        let column = div()
            .id(self.id)
            .flex()
            .flex_col()
            .flex_none()
            .when(!still, |this| {
                this.h(height.get() * part)
                    .mb(-self.gap * (1. - part))
                    .opacity(part)
            })
            .child(inside);
        Part {
            child: match self.measured {
                true => column.test_support().into_any_element(),
                false => column.into_any_element(),
            },
            cut: !still,
            untouched: !open,
            part: keys,
        }
        .into_any_element()
    }
}

/// Its child, cut above and below at its own edges, but not at its sides, where
/// marks reach past it; or one that the mouse goes through.
struct Part {
    child: AnyElement,
    cut: bool,
    untouched: bool,
    /// By which the focus is found in it, see [`Keys`].
    part: FocusHandle,
}

impl Part {
    fn mask(&self, bounds: Bounds<Pixels>, window: &Window) -> Option<ContentMask<Pixels>> {
        let bounds = Bounds::new(
            point(Pixels::ZERO, bounds.top()),
            extent(window.viewport_size().width, bounds.size.height),
        );
        self.cut.then_some(ContentMask { bounds })
    }
}

impl Element for Part {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_focus_handle(&self.part, cx);
        // Where the mouse meets something is noted here together with what it
        // is cut to. Painting has a mask of its own.
        let mask = match self.untouched {
            true => Some(ContentMask {
                bounds: Bounds::default(),
            }),
            false => self.mask(bounds, window),
        };
        window.with_content_mask(mask, |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(self.mask(bounds, window), |window| {
            self.child.paint(window, cx);
        });
    }
}

// The mark of what is chosen

/// Where the chosen one of a row or list is drawn, told by itself.
type Spot = Rc<Cell<Option<Bounds<Pixels>>>>;

/// The ground of what is chosen in a row or a list, which glides from the old
/// to the new one. Put it into the element around the choices, before them, so
/// that it is painted under them; that element has to be `relative`. The chosen
/// one goes through [`Glide::on`] and has no ground of its own.
///
/// If the chosen one is only drawn elsewhere, as after a scroll or when the
/// window has another size, the mark is there at once.
#[derive(Clone)]
pub struct Glide {
    id: ElementId,
    chosen: Option<ElementId>,
    spot: Spot,
    color: Rgba,
    corners: Corners<Pixels>,
    clipped: bool,
}

/// `chosen` tells which one it is; `None` if there is none.
pub fn glide(id: impl Into<ElementId>, chosen: Option<impl Into<ElementId>>) -> Glide {
    Glide {
        id: id.into(),
        chosen: chosen.map(Into::into),
        spot: Rc::default(),
        color: color::RAISED,
        corners: Corners::default(),
        clipped: false,
    }
}

impl Glide {
    pub fn rounded(mut self, radius: Pixels) -> Self {
        self.corners = Corners::all(radius);
        self
    }

    /// For a mark at the left edge of the window.
    pub fn rounded_right(mut self, radius: Pixels) -> Self {
        (self.corners.top_right, self.corners.bottom_right) = (radius, radius);
        self
    }

    /// Cut at the edges of the element it is in, for choices that scroll in it.
    pub fn clipped(mut self) -> Self {
        self.clipped = true;
        self
    }

    pub fn color(mut self, color: Rgba) -> Self {
        self.color = color;
        self
    }

    /// `child`, on which the mark lies if it is the `chosen` one. Its place is
    /// what it was without.
    pub fn on(&self, chosen: bool, child: impl IntoElement) -> AnyElement {
        if !chosen {
            return child.into_any_element();
        }
        Marked {
            child: child.into_any_element(),
            spot: self.spot.clone(),
        }
        .into_any_element()
    }
}

struct Marked {
    child: AnyElement,
    spot: Spot,
}

impl Element for Marked {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.spot.set(Some(bounds));
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// Of the mark, in the element around the choices.
#[derive(Clone)]
struct Moved {
    chosen: Option<ElementId>,
    from: Option<Bounds<Pixels>>,
    /// Where it was painted last.
    at: Option<Bounds<Pixels>>,
    since: Option<Instant>,
    seen: TransitionState<f32>,
}

impl Element for Glide {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        // Elsewhere it has no size: over the padding of a list it would count
        // as something to scroll to.
        style.size = match self.clipped {
            true => extent(relative(1.).into(), relative(1.).into()),
            false => extent(px(0.).into(), px(0.).into()),
        };
        if self.clipped {
            style.inset.top = px(0.).into();
            style.inset.left = px(0.).into();
        }
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(id) = id else {
            return;
        };
        // All places are told by now, as painting comes after them. They are
        // kept from the corner of this element, so that what is around it can
        // move without the mark gliding after it.
        let corner = bounds.origin;
        let target = self
            .spot
            .get()
            .map(|spot| Bounds::new(spot.origin - corner, spot.size));
        let chosen = self.chosen.clone().filter(|_| target.is_some());
        let (at, seen) = window.with_element_state(id, |moved: Option<Moved>, window| {
            let mut moved = moved.unwrap_or_else(|| Moved {
                chosen: chosen.clone(),
                from: None,
                at: target,
                since: None,
                seen: TransitionState::default(),
            });
            if moved.chosen != chosen {
                // From where it is now, also in the middle of a move. If there
                // was none, it only fades in.
                let was = moved.chosen.is_some() && chosen.is_some();
                moved.from = moved.at.filter(|_| was);
                moved.since = moved.from.map(|_| cx.background_executor().now());
                moved.chosen = chosen;
            }
            if let Some(target) = target {
                let part = moved.since.map_or(1., |since| way(since, window, cx));
                if part >= 1. {
                    moved.since = None;
                }
                moved.at = Some(match moved.from {
                    Some(from) if part < 1. => from.interpolate(&target, part),
                    _ => target,
                });
            }
            let there = if target.is_some() { 1. } else { 0. };
            let policy = Transition::new(motion::QUICK).easing(slowing());
            let seen = moved.seen.sample(there, policy, window, cx).value;
            ((moved.at, seen), moved)
        });
        let Some(at) = at.filter(|_| seen > 0.) else {
            return;
        };
        let shown = Bounds::new(at.origin + corner, at.size);
        let color = Rgba {
            a: self.color.a * seen,
            ..self.color
        };
        let mask = self.clipped.then_some(ContentMask { bounds });
        window.with_content_mask(mask, |window| {
            window.paint_quad(fill(shown, color).corner_radii(self.corners));
        });
    }
}

// What opens from a button

pub(crate) type Panel = Box<dyn FnOnce(&mut Window, &mut App) -> AnyElement>;

/// A panel that opens from a button. The kit takes it away in the frame that
/// it is closed in; this shows it a moment longer, going.
#[derive(Clone)]
pub(crate) struct Passing {
    kept: Entity<Passed>,
    panel: Rc<Cell<Option<Panel>>>,
    /// Where it comes from, seen from its place.
    from: Pixels,
}

struct Passed {
    seen: TransitionState<f32>,
    /// Its place, once it stands.
    at: Rc<Cell<Bounds<Pixels>>>,
    keys: Keys,
}

pub(crate) fn passing(
    id: impl Into<ElementId>,
    from: Pixels,
    panel: Panel,
    window: &mut Window,
    cx: &mut App,
) -> Passing {
    Passing {
        kept: window.use_keyed_state((id.into(), "passed"), cx, |_, cx| Passed {
            seen: TransitionState::default(),
            at: Rc::default(),
            keys: Keys::new(cx),
        }),
        panel: Rc::new(Cell::new(Some(panel))),
        from,
    }
}

impl Passing {
    /// The panel, for the popup of the kit. It asks for it only while it is
    /// open.
    pub(crate) fn open(&self, window: &mut Window, cx: &mut App) -> AnyElement {
        let Some(panel) = self.panel.take() else {
            return gpui_kit::Empty.into_any_element();
        };
        let (seen, at, keys) = self.kept.update(cx, |kept, cx| {
            kept.keys.follow(true, window, cx);
            let part = kept.keys.part.clone();
            (kept.seen.clone(), kept.at.clone(), part)
        });
        let part = seen.sample(1., coming(true), window, cx).value;
        let away = point(Pixels::ZERO, self.from * (1. - part));
        let panel = div()
            .risen(part, self.from)
            .on_prepaint(move |bounds, _, _| at.set(bounds - away))
            .child(panel(window, cx));
        Part {
            child: panel.into_any_element(),
            cut: false,
            untouched: false,
            part: keys,
        }
        .into_any_element()
    }

    /// Goes around the button, whose place it leaves as it is.
    pub(crate) fn around(self, trigger: impl IntoElement) -> impl IntoElement {
        AroundTrigger {
            passing: self,
            trigger: trigger.into_any_element(),
        }
    }
}

#[derive(IntoElement)]
struct AroundTrigger {
    passing: Passing,
    trigger: AnyElement,
}

impl RenderOnce for AroundTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The kit has drawn it by now if it is open.
        let going = self.passing.panel.take().and_then(|panel| {
            let (seen, at, keys) = self.passing.kept.update(cx, |kept, cx| {
                kept.keys.follow(false, window, cx);
                let part = kept.keys.part.clone();
                (kept.seen.clone(), kept.at.get(), part)
            });
            let part = seen.sample(0., coming(false), window, cx).value;
            (part > 0.).then(|| {
                let panel = div()
                    .id("passing")
                    .w(at.size.width)
                    .h(at.size.height)
                    .risen(part, self.passing.from)
                    .child(panel(window, cx));
                let panel = Part {
                    child: panel.into_any_element(),
                    cut: false,
                    untouched: true,
                    part: keys,
                };
                deferred(anchored().position(at.origin).child(panel))
                    .with_priority(TOP_PRIORITY - 1)
                    .into_any_element()
            })
        });
        WithGoing {
            child: self.trigger,
            going,
        }
    }
}

/// `child`, and beside it something that has no place in the layout.
struct WithGoing {
    child: AnyElement,
    going: Option<AnyElement>,
}

impl Element for WithGoing {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
        if let Some(going) = &mut self.going {
            let space = window.viewport_size().map(AvailableSpace::Definite);
            going.prepaint_as_root(Point::default(), space, window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        if let Some(going) = &mut self.going {
            going.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::size;

    #[test]
    fn nothing_moves_longer_than_a_quarter_of_a_second() {
        for length in [motion::QUICK, motion::LEAVE, motion::MOVE, motion::ENTER] {
            assert!(length.as_millis() <= 250);
        }
        assert!(motion::LEAVE < motion::ENTER);
        assert!(size::ARRIVE <= px(8.));
    }

    #[test]
    fn what_moves_slows_down_and_never_goes_past_its_place() {
        let curve = slowing();
        let at: Vec<f32> = (0..=20).map(|i| curve.sample(i as f32 / 20.)).collect();
        assert_eq!((at[0], at[20]), (0., 1.));
        assert!(at.windows(2).all(|two| two[0] <= two[1]));
        assert!(at[10] > 0.8, "{}", at[10]);
    }

    #[test]
    fn a_mix_ends_in_exactly_the_two_colors() {
        assert_eq!(mix(color::RAISED, color::ACCENT, 0.), color::RAISED);
        assert_eq!(mix(color::RAISED, color::ACCENT, 1.), color::ACCENT);
    }
}
