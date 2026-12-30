//! What there is of a kind: first what the friend put in, which can be turned off all at
//! once. Then what the server has, what the owner sends before all else, and where the game
//! may be without it with a switch.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    AnyElement, App, Context, Div, ExternalPaths, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point,
    Rgba, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, base::ElementExt as _, div, point, prelude::FluentBuilder as _,
};
use mcsm_link::{File, Pack, Place, Source};
use mcsm_ui::{
    IconName, card, context_menu,
    find::modrinth_page,
    focus_mark, icon_button, menu_entry, pointer_is_back, switch,
    tokens::{self, StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    backend::Reach,
    fit::{self, Ask, Plan},
    line::{shown_name, with},
    own::{At, List, Mine},
    pages::{find::section, server::name_of},
    parts::{cut, nothing_here, said, tile},
    shell::Shell,
    shown::{Files, Id, Of, Shown},
};

pub(crate) struct Contents {
    focus: FocusHandle,
    cursor: Cursor,
    /// The list that is of.
    of: Option<(Id, Place)>,
    scroll: ScrollHandle,
    /// How much of the list was seen at once last.
    tall: Pixels,
    /// Of the switch of all that the friend put in.
    all: FocusHandle,
    /// Below the button of the menu of the line the keyboard stands at.
    below: Below,
    pub(crate) lines: Lines,
    /// The lines that were in front last, by which the scrolling is kept.
    was: Option<Rc<Made>>,
    /// Where the other lists were left.
    left: HashMap<(Id, Place), Left>,
}

/// How a list was left, to be found so again.
struct Left {
    cursor: Cursor,
    scroll: ScrollHandle,
    was: Option<Rc<Made>>,
}

/// How many lines are drawn before it is known how many are seen.
const FIRST: usize = 24;

impl Contents {
    pub(crate) fn new(cx: &mut Context<Shell>) -> Contents {
        Contents {
            focus: cx.focus_handle(),
            cursor: Cursor::default(),
            of: None,
            scroll: ScrollHandle::new(),
            tall: Pixels::ZERO,
            all: cx.focus_handle(),
            below: Rc::default(),
            lines: Lines::default(),
            was: None,
            left: HashMap::new(),
        }
    }

    /// Goes to another list, and leaves this one as it is.
    fn go_to(&mut self, list: (Id, Place)) {
        let to = self.left.remove(&list);
        let to = to.unwrap_or_else(|| Left {
            cursor: Cursor::default(),
            scroll: ScrollHandle::new(),
            was: None,
        });
        let left = Left {
            cursor: std::mem::replace(&mut self.cursor, to.cursor),
            scroll: std::mem::replace(&mut self.scroll, to.scroll),
            was: std::mem::replace(&mut self.was, to.was),
        };
        if let Some(from) = self.of.replace(list) {
            self.left.insert(from, left);
        }
        self.tall = Pixels::ZERO;
    }

    /// Keeps the lines that are read where they are when others come or go. A line that went
    /// leaves its place to the next. A list at its top stays there, unless that would take
    /// the line of the keyboard out of sight.
    fn keep_place(&mut self, made: &Rc<Made>, has_keyboard: bool) {
        let Some(was) = self.was.replace(made.clone()) else {
            return;
        };
        if Rc::ptr_eq(&was, made) {
            return;
        }
        // Where the chosen line was and where it is, if it was seen.
        let chosen = self.cursor.file.as_ref().filter(|_| has_keyboard);
        let chosen = chosen.and_then(|file| {
            let (from, to) = (was.line_of(file)?, made.line_of(file)?);
            let top = was.places.top(from) + self.scroll.offset().y;
            let below = self.scroll.bounds().size.height;
            let seen = top < below && top + size::CONTENT_ROW > Pixels::ZERO;
            seen.then_some((top, to))
        });
        self.keep_first(&was, made);
        // A line that did not move is left as it is, also where half of it is seen.
        if let Some((top, at)) = chosen
            && made.places.top(at) + self.scroll.offset().y != top
        {
            self.bring_into_view(made.places, at);
        }
    }

    /// Keeps the first line that is seen where it is, in a list that is not at its top.
    fn keep_first(&mut self, was: &Made, made: &Made) {
        let mut offset = self.scroll.offset();
        if offset.y >= Pixels::ZERO {
            return;
        }
        let first = was
            .places
            .first(|at| was.places.top(at) + size::CONTENT_ROW > -offset.y);
        // Of the first that is seen, or of the next that is still there: both places.
        let mut left = was.rows.iter().enumerate().skip(first);
        let stays = left.find_map(|(at, row)| Some((at, made.line_of(&row.file())?)));
        if let Some((from, to)) = stays {
            offset.y += was.places.top(from) - made.places.top(to);
            offset.y = offset.y.min(Pixels::ZERO);
            self.scroll.set_offset(offset);
        }
    }

    /// Scrolls no further than the line needs to be seen, with the words over the first of
    /// each group.
    fn bring_into_view(&self, places: Places, at: usize) {
        let (top, seen) = (places.top(at), self.scroll.bounds().size.height);
        let above = match at {
            0 => top,
            at if at == places.own => size::LAUNCHER_GROUP,
            _ => Pixels::ZERO,
        };
        let mut offset = self.scroll.offset();
        offset.y = offset
            .y
            .min(seen - top - size::CONTENT_ROW)
            .max(above - top);
        self.scroll.set_offset(offset);
    }
}

/// The line the keyboard stands at. What was chosen is a file, not a number: it is that
/// wherever its line comes to stand.
#[derive(Default)]
struct Cursor {
    /// Where it was seen last, from which the arrows go on once its file is gone.
    at: usize,
    /// `None` until a file is chosen: it is whatever stands there then.
    file: Option<Chosen>,
}

impl Cursor {
    /// The line it stands at now. `None` once its file is gone.
    fn line(&self, made: &Made) -> Option<usize> {
        match &self.file {
            Some(file) => made.line_of(file),
            None => made.rows.len().checked_sub(1).map(|last| self.at.min(last)),
        }
    }
}

/// By this the file of a line is known again.
#[derive(Clone)]
enum Chosen {
    /// One the server has, by its name.
    Server(String),
    Mine(At),
}

/// A line of the list.
#[derive(Clone)]
struct Row {
    title: String,
    /// Of its tile: by the whole title, as on the page of the manager.
    ground: Rgba,
    /// The name of its file.
    name: String,
    /// By this its parts are told apart: of two files that have one name while they are
    /// on the second has another.
    key: String,
    said: String,
    /// It says what the friend has to do.
    warns: bool,
    /// The owner sent it since the friend agreed last.
    is_new: bool,
    /// `None` for what the game may not be without.
    on: Option<bool>,
    /// What the friend put in.
    mine: Option<Mine>,
}

/// Whether the list of the server is still to come: its manager is reached, and nothing went
/// wrong.
pub(crate) fn waits(shown: &Shown, id: &Id) -> bool {
    let of = shown.of.get(id);
    let is_reached = shown
        .find(id)
        .is_some_and(|(manager, _)| matches!(manager.reach, Reach::There { .. }));
    is_reached && of.is_none_or(|of| of.pack.is_none() && matches!(of.files, Files::Unknown))
}

/// Said in place of what is still to come.
pub(crate) fn waiting() -> Div {
    nothing_here("contents-wait", "파일을 확인하는 중")
}

/// `None` while the list of the server is not known.
fn rows(shown: &Shown, id: &Id, place: Place) -> Option<Vec<Row>> {
    let of = shown.of.get(id)?;
    let plan = match &of.files {
        Files::Known(known) => Some(&known.plan),
        _ => None,
    };
    let is_new = |file: &File| {
        plan.is_some_and(|plan| {
            matches!(plan.ask, Ask::NewFromHost(_)) && plan.from_host.contains(&file.sha512)
        })
    };
    let by_hand = |file: &File| {
        plan.is_some_and(|plan| plan.by_hand.iter().any(|web| web.sha512 == file.sha512))
    };
    // What the friend put in is known also before the list of the server is.
    let mut keys = HashSet::new();
    let mine = of.mine.of(place).map(|one| {
        let from = match one.project {
            Some(_) => "Modrinth",
            None => "직접 넣음",
        };
        let reason = one.reason();
        Row {
            title: shown_name(&one.title).into(),
            ground: color::tile_of(&one.title),
            name: one.name.clone(),
            key: {
                let key = format!("{}#{}", one.name, one.at.mark());
                match keys.insert(key.clone()) {
                    true => key,
                    false => format!("{key}-off"),
                }
            },
            warns: reason.is_some(),
            said: reason.unwrap_or_else(|| match &one.number {
                Some(number) => format!("{number}, {from}"),
                None => from.to_string(),
            }),
            is_new: false,
            on: Some(one.on && one.bad.is_none()),
            mine: Some(one.clone()),
        }
    });
    let mine: Vec<Row> = mine.collect();
    if of.pack.is_none() && mine.is_empty() {
        return None;
    }
    let files = of.pack.iter().flat_map(|pack| &pack.files);
    let mut files: Vec<&File> = files.filter(|file| file.place == place).collect();
    // The others stay as they come.
    files.sort_by_key(|file| !matches!(file.from, Source::Host));
    let rows = files.into_iter().map(|file| {
        let warns = by_hand(file);
        let from = match file.from {
            Source::Host => "서버 주인이 보냄",
            Source::Modrinth { .. } => "Modrinth",
            Source::Web { .. } => "CurseForge",
        };
        let said = match (warns, &file.number) {
            (true, _) => "직접 받아야 합니다".to_string(),
            (false, Some(number)) => format!("{number}, {from}"),
            (false, None) => from.to_string(),
        };
        Row {
            said,
            warns,
            is_new: is_new(file),
            on: (!fit::must(file)).then(|| !of.own.is_off(place, &file.name)),
            title: shown_name(&file.title).into(),
            ground: color::tile_of(&file.title),
            name: file.name.clone(),
            key: file.name.clone(),
            mine: None,
        }
    });
    Some(mine.into_iter().chain(rows).collect())
}

/// The lines of a list, and where they are.
struct Made {
    rows: Vec<Row>,
    places: Places,
}

impl Row {
    fn file(&self) -> Chosen {
        match &self.mine {
            Some(one) => Chosen::Mine(one.at.clone()),
            None => Chosen::Server(self.name.clone()),
        }
    }
}

impl Made {
    fn line_of(&self, file: &Chosen) -> Option<usize> {
        let at = match file {
            Chosen::Server(name) => {
                return self
                    .rows
                    .iter()
                    .position(|row| row.mine.is_none() && row.name == *name);
            }
            Chosen::Mine(at) => at,
        };
        let line = |is: &dyn Fn(&At) -> bool| {
            let mut rows = self.rows.iter();
            rows.position(|row| row.mine.as_ref().is_some_and(|one| is(&one.at)))
        };
        // Turned on or off meanwhile, it is that file still.
        line(&|one| one == at).or_else(|| line(&|one| one.is_same_file(at)))
    }
}

/// What the lines of a list are made of. While it is the same, so are they.
#[derive(PartialEq, Eq)]
struct MadeOf {
    id: Id,
    place: Place,
    pack: Option<Arc<Pack>>,
    mine: Arc<List>,
    plan: Option<Arc<Plan>>,
    off: Vec<(Place, String)>,
}

/// The lines of the list in front and how many each tab has, made anew only when
/// something in them changed: not for a word of progress, nor while the list is
/// scrolled.
#[derive(Default)]
pub(crate) struct Lines {
    made: Option<(MadeOf, Rc<Made>)>,
    counted: Option<Counted>,
}

/// The list of the server and the friend's own, and how many of each kind they have.
type Counted = (Option<Arc<Pack>>, Arc<List>, [usize; 3]);

impl Lines {
    /// `None` while the list of the server is not known.
    fn of(&mut self, shown: &Shown, id: &Id, place: Place) -> Option<Rc<Made>> {
        let of = shown.of.get(id)?;
        let plan = match &of.files {
            Files::Known(known) => Some(known.plan.clone()),
            _ => None,
        };
        let now = MadeOf {
            id: id.clone(),
            place,
            pack: of.pack.clone(),
            mine: of.mine.clone(),
            plan,
            off: of.own.off.clone(),
        };
        if let Some((was, made)) = &mut self.made
            && *was == now
        {
            // By these they are told apart at once the next time.
            *was = now;
            return Some(made.clone());
        }
        let rows = rows(shown, id, place)?;
        let places = Places::of(&rows);
        let made = Rc::new(Made { rows, places });
        self.made = Some((now, made.clone()));
        Some(made)
    }

    /// How many the server and the friend have of each kind, as [`Place`] counts them.
    pub(crate) fn counts(&mut self, of: &Of) -> [usize; 3] {
        if let Some((pack, mine, counts)) = &self.counted
            && *pack == of.pack
            && *mine == of.mine
        {
            return *counts;
        }
        let mut counts = [0; 3];
        let files = of.pack.iter().flat_map(|pack| &pack.files);
        let places = files.map(|file| file.place);
        for place in places.chain(of.mine.files.iter().map(|one| one.place)) {
            counts[place as usize] += 1;
        }
        self.counted = Some((of.pack.clone(), of.mine.clone(), counts));
        counts
    }
}

/// How high all of a list is, and where each of its lines begins. Only those that are
/// seen are drawn.
#[derive(Clone, Copy)]
struct Places {
    own: usize,
    servers: usize,
}

impl Places {
    fn of(rows: &[Row]) -> Places {
        let own = rows.iter().filter(|row| row.mine.is_some()).count();
        Places {
            own,
            servers: rows.len() - own,
        }
    }

    /// Where the words over what the server has begin.
    fn group(self) -> Pixels {
        match self.own {
            0 => Pixels::ZERO,
            _ => self.top(self.own - 1) + size::CONTENT_ROW + size::LAUNCHER_GROUP_ABOVE,
        }
    }

    fn top(self, at: usize) -> Pixels {
        match at.checked_sub(self.own) {
            None => size::LAUNCHER_GROUP_OWN + size::CONTENT_ROW * at as f32,
            Some(at) => self.group() + size::LAUNCHER_GROUP + size::CONTENT_ROW * at as f32,
        }
    }

    /// Of a list that has a line.
    fn high(self) -> Pixels {
        self.top(self.own + self.servers - 1) + size::CONTENT_ROW
    }

    /// Those that lie between these two heights, found without walking the others.
    fn between(self, from: Pixels, to: Pixels) -> Range<usize> {
        let first = self.first(|at| self.top(at) + size::CONTENT_ROW >= from);
        let end = self.first(|at| self.top(at) > to);
        first..end.max(first)
    }

    /// The first line of which this holds, as it then does of all that come after.
    fn first(self, holds: impl Fn(usize) -> bool) -> usize {
        let (mut low, mut high) = (0, self.servers + self.own);
        while low < high {
            let middle = low + (high - low) / 2;
            match holds(middle) {
                true => high = middle,
                false => low = middle + 1,
            }
        }
        low
    }
}

/// Where a menu opens: at the mouse, or below its button.
type Below = Rc<Cell<Option<Point<Pixels>>>>;

impl Shell {
    /// The list, into which files can be let go.
    pub(crate) fn contents_area(
        &mut self,
        id: &Id,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = self.contents_list(id, place, window, cx);
        // Nothing but the friend's own is known yet: the rest is said to come below it.
        let waits = self.server.contents.was.is_some() && waits(self.shown(cx), id);
        let id = id.clone();
        div()
            .id("contents-area")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .rounded(radius::CARD)
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAIL))
            .on_drop(cx.listener(move |shell, dropped: &ExternalPaths, _, cx| {
                shell.put_files(&id, place, dropped.paths().to_vec(), cx);
            }))
            .child(list)
            .when(waits, |this| this.child(waiting().min_h(size::CONTENT_ROW)))
            .into_any_element()
    }

    /// Keeps the keyboard in the list when what it was at goes: at no line, from which the
    /// arrows go on, or at what adds a file once there is no list.
    pub(crate) fn follow_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.server.contents;
        if !list.focus.contains_focused(window, cx) {
            return;
        }
        let lines = self.lines_in_front(cx);
        let lines = lines.filter(|(made, _)| !made.rows.is_empty());
        let list = &self.server.contents;
        let to = match lines {
            None => &self.server.find,
            Some((made, here)) => {
                let is_there = match list.all.is_focused(window) {
                    true => made.places.own > 0,
                    // A line without a switch or a menu has nothing that can have the focus.
                    false => here.is_some_and(|at| {
                        let row = &made.rows[at];
                        row.on.is_some() || row.mine.is_some()
                    }),
                };
                if is_there || list.focus.is_focused(window) {
                    return;
                }
                &list.focus
            }
        };
        to.clone().focus(window, cx);
    }

    /// The line of the keyboard is not left under what opens below the list. One that was
    /// not seen before stays where it is.
    fn contents_resized(&mut self, window: &Window, cx: &mut Context<Self>) {
        let list = &mut self.server.contents;
        let now = list.scroll.bounds().size.height;
        let was = std::mem::replace(&mut list.tall, now);
        // Only as many lines were drawn as were seen before.
        if now > was {
            cx.notify();
        }
        if now >= was || !list.focus.contains_focused(window, cx) {
            return;
        }
        let Some((made, Some(at))) = self.lines_in_front(cx) else {
            return;
        };
        let list = &self.server.contents;
        let top = made.places.top(at) + list.scroll.offset().y;
        if top < was && top + size::CONTENT_ROW > Pixels::ZERO {
            list.bring_into_view(made.places, at);
            cx.notify();
        }
    }

    fn contents_list(
        &mut self,
        id: &Id,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = (id.clone(), place);
        if self.server.contents.of.as_ref() != Some(&list) {
            self.server.contents.go_to(list);
        }
        let name = name_of(place);
        let shown = self.shown(cx);
        let Some(made) = self.server.contents.lines.of(shown, id, place) else {
            self.server.contents.was = None;
            let shown = self.shown(cx);
            let there = shown
                .find(id)
                .is_some_and(|(manager, _)| matches!(manager.reach, Reach::There { .. }));
            // Why it is so is told in the line above.
            let words = match there {
                _ if waits(shown, id) => return waiting().into_any_element(),
                true => "목록을 받지 못했습니다",
                false => "연결되면 목록이 보입니다",
            };
            return nothing_here("contents-unknown", words).into_any_element();
        };
        let focused = self.server.contents.focus.contains_focused(window, cx);
        self.server.contents.keep_place(&made, focused);
        let count = made.rows.len();
        if count == 0 {
            let words = format!("{} 없습니다", with(name, "이", "가"));
            return nothing_here("contents-none", words).into_any_element();
        }
        let cursor = &mut self.server.contents.cursor;
        let here = cursor.line(&made);
        cursor.at = here.unwrap_or(cursor.at).min(count - 1);
        // Once the keyboard is seen to stand at a line, that file is the chosen one.
        if let Some(at) = here
            && (focused || cursor.file.is_some())
        {
            cursor.file = Some(made.rows[at].file());
        }
        let places = made.places;
        let scroll = self.server.contents.scroll.clone();
        let all_focus = self.server.contents.all.clone();
        // Until it was laid out once, what the largest window shows.
        let seen = match scroll.bounds().size.height {
            Pixels::ZERO => size::CONTENT_ROW * FIRST as f32,
            seen => seen,
        };
        let from = -scroll.offset().y;
        let near = places.between(from - size::CONTENT_ROW, from + seen + size::CONTENT_ROW);
        // What the keyboard stands at is read also while it is not seen.
        let above = here.filter(|at| *at < near.start);
        let below = here.filter(|at| *at >= near.end);
        let of = self.shown(cx).of.get(id);
        let all_off = of.is_some_and(|of| of.mine.is_all_off(place));
        let mut lines = Vec::new();
        for at in above.into_iter().chain(near).chain(below) {
            let row = made.rows[at].clone();
            let cursor = here == Some(at);
            let line = self.contents_row(id, (at, count), cursor, row, all_off, window, cx);
            lines.push(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(places.top(at))
                    .child(line),
            );
        }
        let all = div()
            .relative()
            .flex_none()
            .w_full()
            .h(places.high())
            .when(places.own > 0, |this| {
                let (launcher, id) = (self.launcher.clone(), id.clone());
                let shell = cx.entity().downgrade();
                let words = match all_off {
                    true => "내가 넣은 것, 모두 꺼짐",
                    false => "내가 넣은 것",
                };
                this.child(
                    group(size::LAUNCHER_GROUP_OWN)
                        .top_0()
                        .child(div().flex_1().child(said("contents-own", words)))
                        .child(
                            switch("contents-all", "내가 넣은 것 모두 켜기", !all_off)
                                .track_focus(&all_focus)
                                .on_change(move |on, window, cx| {
                                    if window.last_input_was_keyboard()
                                        && !shell
                                            .update(cx, |shell, cx| shell.sees_all(cx))
                                            .unwrap_or(false)
                                    {
                                        return;
                                    }
                                    launcher.read(cx).desk().turn_all(&id, place, on);
                                }),
                        ),
                )
            })
            .when(places.servers > 0, |this| {
                this.child(
                    group(size::LAUNCHER_GROUP)
                        .top(places.group())
                        .child(said("contents-of-server", "서버")),
                )
            })
            .children(lines);
        let list = div()
            .id("contents-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label(SharedString::from(format!("{name} 목록")))
            .track_focus(
                &self
                    .server
                    .contents
                    .focus
                    .clone()
                    .tab_index(0)
                    .tab_stop(true),
            )
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .on_key_down(cx.listener(|shell, event, window, cx| {
                shell.contents_key(event, window, cx);
            }))
            .child(all);
        // Where no line can show the focus, the list does.
        let is_seen = here.is_some_and(|at| {
            let top = places.top(at);
            top < from + seen && top + size::CONTENT_ROW > from
        });
        let mark = focus_mark(&self.server.contents.focus, radius::CARD, window);
        let (shell, tall) = (cx.entity().downgrade(), self.server.contents.tall);
        let shown = scroll.clone();
        let area = card()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            // The scroll bar has its place beside the lines.
            .pr(size::BAR_ROOM)
            .child(list)
            .children(mark.filter(|_| !is_seen))
            .on_prepaint(move |_, window, cx| {
                if shown.bounds().size.height != tall {
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.contents_resized(window, cx));
                    });
                }
            });
        with_scrollbar(area, "contents-bar", &scroll, size::FILE_LIST_PAD)
            .h(places.high() + size::FILE_LIST_PAD * 2.)
            .flex_shrink(1.)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn contents_row(
        &self,
        id: &Id,
        (at, count): (usize, usize),
        cursor: bool,
        row: Row,
        all_off: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.server.contents;
        let file = row.file();
        let focused = cursor && list.focus.is_focused(window) && window.last_input_was_keyboard();
        let Row {
            title,
            ground,
            name,
            key,
            said: says,
            warns,
            is_new,
            on,
            mine,
        } = row;
        // It is off as long as all are. What it is in itself is kept, and comes back.
        let rests = mine.is_some() && all_off;
        let on = on.map(|on| on && !rests);
        let is_bad = mine.as_ref().is_some_and(|one| one.bad.is_some());
        let dimmed = match on {
            Some(false) => tokens::OFF_OPACITY,
            Some(true) | None => 1.,
        };
        let is_on = match on {
            Some(true) => ", 켜짐",
            Some(false) => ", 꺼짐",
            None => "",
        };
        let new = if is_new { "새 모드, " } else { "" };
        let kind = match mine {
            Some(_) => "mine",
            None => "content",
        };
        let toggle = on.map(|on| {
            let (id, name) = (id.clone(), name.clone());
            let launcher = self.launcher.clone();
            let own = mine.as_ref().map(|one| one.at.clone());
            let place = list.of.as_ref().map(|(_, place)| *place);
            let shell = cx.entity().downgrade();
            switch(
                SharedString::from(format!("{kind}-on-{key}")),
                format!("{title} 켜기"),
                on,
            )
            .disabled(is_bad || rests)
            .tab_stop(cursor)
            .on_change(move |on, window, cx| {
                // A key reaches it also where the wheel or a new line took it out of sight.
                if window.last_input_was_keyboard()
                    && !shell
                        .update(cx, |shell, cx| shell.sees_line(at, cx))
                        .unwrap_or(false)
                {
                    return;
                }
                let desk = launcher.read(cx).desk();
                match (&own, place) {
                    (Some(at), _) => desk.turn_mine(&id, at, on),
                    (None, Some(place)) => desk.turn(&id, place, &name, on),
                    _ => {}
                }
            })
        });
        let below: Below = match cursor {
            true => list.below.clone(),
            false => Rc::default(),
        };
        let dots = mine.as_ref().map(|one| {
            let (drawn, opens) = (below.clone(), below.clone());
            let (id, one) = (id.clone(), one.clone());
            let button = icon_button(
                SharedString::from(format!("mine-menu-{key}")),
                IconName::Ellipsis,
                &format!("{title} 메뉴"),
            )
            .small()
            .tab_stop(cursor)
            .on_click(cx.listener(move |shell, _, window, cx| {
                // As with Space: what is opened by a key is about a line that is seen.
                if window.last_input_was_keyboard() && !shell.sees_line(at, cx) {
                    return;
                }
                if let Some(at) = opens.get() {
                    shell.show_menu(&id, &one, at, window, cx);
                }
            }));
            div()
                .flex_none()
                .child(button)
                .on_prepaint(move |bounds, _, _| {
                    let left = bounds.right() - size::CONTEXT_MENU;
                    drawn.set(Some(point(left, bounds.bottom() + size::CONTENT_MENU_GAP)));
                })
        });
        let menu_of = mine.clone().map(|one| (id.clone(), one));
        let pad = match dots {
            Some(_) => size::CONTENT_ROW_PAD_X,
            // The menu of a line has its place here, as the friend's own have one.
            None => size::CONTENT_ROW_PAD_X + size::CONTENT_ROW_GAP + size::ICON_BUTTON_SMALL,
        };
        div()
            // By its file, so that what has the focus in it keeps it where the line goes.
            .id(SharedString::from(format!("{kind}-row-{key}")))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(title.clone()))
            .aria_description(SharedString::from(format!("{new}{says}{is_on}")))
            .aria_selected(cursor)
            .aria_position_in_set(at + 1)
            .aria_size_of_set(count)
            // The list has the focus; this is what is read.
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .h(size::CONTENT_ROW)
            .w_full()
            .flex()
            .items_center()
            .gap(size::CONTENT_ROW_GAP)
            .pl(size::CONTENT_ROW_PAD_X)
            .pr(pad)
            .rounded(radius::CONTROL)
            .hover(|row| row.bg(color::RAIL))
            .on_mouse_down(MouseButton::Left, {
                let file = file.clone();
                cx.listener(move |shell, _, _, cx| {
                    let file = Some(file.clone());
                    shell.server.contents.cursor = Cursor { at, file };
                    cx.notify();
                })
            })
            .when_some(menu_of, |this, (id, one)| {
                this.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |shell, event: &MouseDownEvent, window, cx| {
                        let file = Some(file.clone());
                        shell.server.contents.cursor = Cursor { at, file };
                        shell.show_menu(&id, &one, event.position, window, cx);
                        cx.notify();
                    }),
                )
            })
            .child(tile(&title, ground, size::CONTENT_TILE).opacity(dimmed))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().opacity(dimmed).child(cut(
                        SharedString::from(format!("{kind}-name-{key}")),
                        title,
                        text::LABEL,
                        focused,
                    )))
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(if warns { color::WAIT } else { color::DIM })
                            .truncate()
                            .child(says),
                    ),
            )
            .when(is_new, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(size::BADGE_PAD_X)
                        .py(size::BADGE_PAD_Y)
                        .rounded(radius::BADGE)
                        .bg(color::ACCENT)
                        .text(text::BADGE)
                        .text_color(color::ON_ACCENT)
                        .child("새 모드"),
                )
            })
            .children(toggle)
            .children(dots)
            .when(focused, |this| {
                let out = size::FOCUS_LINE + size::FOCUS_GAP;
                let mark = focus_mark(&list.focus, radius::CONTROL, window);
                this.child(
                    div()
                        .absolute()
                        .top(out)
                        .bottom(out)
                        .left(out)
                        .right(out)
                        .children(mark),
                )
            })
            .into_any_element()
    }

    /// The arrows go from line to line, and Space turns what the line is of on or off.
    fn contents_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (pressed, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        if pressed == "menu" || (pressed == "f10" && held.shift) {
            return self.menu_at_cursor(window, cx);
        }
        // A button of a line takes its own keys.
        if held.modified() || !self.server.contents.focus.is_focused(window) {
            return;
        }
        if pressed == "space" && !event.is_held {
            return self.turn_at_cursor(cx);
        }
        let Some((made, here)) = self.lines_in_front(cx) else {
            return;
        };
        let list = &mut self.server.contents;
        let Some(last) = made.rows.len().checked_sub(1) else {
            return;
        };
        let was = list.cursor.at.min(last);
        let at = match pressed {
            // Of a file that is gone the line that moved up to its place is the next.
            "down" => here.map_or(was, |at| (at + 1).min(last)),
            "up" => here.unwrap_or(was).saturating_sub(1),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        let file = Some(made.rows[at].file());
        list.cursor = Cursor { at, file };
        list.bring_into_view(made.places, at);
        cx.stop_propagation();
        cx.notify();
    }

    /// The lines of the list in front as they are now, and which of them the keyboard
    /// stands at.
    fn lines_in_front(&mut self, cx: &App) -> Option<(Rc<Made>, Option<usize>)> {
        let (id, place) = self.server.contents.of.clone()?;
        let shown = self.shown(cx);
        let made = self.server.contents.lines.of(shown, &id, place)?;
        let here = self.server.contents.cursor.line(&made);
        Some((made, here))
    }

    /// Whether the line is seen. One that is not is brought into view instead of being
    /// turned: nothing is turned that the friend does not see.
    fn sees_line(&mut self, at: usize, cx: &mut Context<Self>) -> bool {
        let Some((made, _)) = self.lines_in_front(cx) else {
            return false;
        };
        let list = &self.server.contents;
        let middle = made.places.top(at) + size::CONTENT_ROW / 2. + list.scroll.offset().y;
        if middle > Pixels::ZERO && middle < list.scroll.bounds().size.height {
            return true;
        }
        list.bring_into_view(made.places, at);
        cx.notify();
        false
    }

    /// The same of the switch of all that is one's own, at the top of the list.
    fn sees_all(&mut self, cx: &mut Context<Self>) -> bool {
        let scroll = &self.server.contents.scroll;
        let mut offset = scroll.offset();
        if offset.y + size::LAUNCHER_GROUP_OWN / 2. > Pixels::ZERO {
            return true;
        }
        offset.y = Pixels::ZERO;
        scroll.set_offset(offset);
        cx.notify();
        false
    }

    fn turn_at_cursor(&mut self, cx: &mut Context<Self>) {
        let Some((id, place)) = self.server.contents.of.clone() else {
            return;
        };
        let Some((made, here)) = self.lines_in_front(cx) else {
            return;
        };
        let row = here.and_then(|at| Some((at, made.rows.get(at)?)));
        if let Some((at, row, on)) = row.and_then(|(at, row)| Some((at, row, row.on?))) {
            cx.stop_propagation();
            if !self.sees_line(at, cx) {
                return;
            }
            let shown = self.shown(cx).of.get(&id);
            let rests = shown.is_some_and(|of| of.mine.is_all_off(place));
            let desk = self.launcher.read(cx).desk();
            match &row.mine {
                None => desk.turn(&id, place, &row.name, !on),
                Some(one) if one.bad.is_none() && !rests => {
                    desk.turn_mine(&id, &one.at, !on);
                }
                Some(_) => {}
            }
        }
    }

    fn menu_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, _)) = self.server.contents.of.clone() else {
            return;
        };
        let lines = self.lines_in_front(cx);
        let one = lines.and_then(|(made, here)| Some((here?, made.rows.get(here?)?.mine.clone()?)));
        if let Some((line, one)) = one {
            cx.stop_propagation();
            if self.sees_line(line, cx)
                && let Some(at) = self.server.contents.below.get()
            {
                self.show_menu(&id, &one, at, window, cx);
            }
        }
    }

    fn show_menu(
        &mut self,
        id: &Id,
        one: &Mine,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut menu = context_menu(one.title.clone());
        let project = one.project.as_ref();
        let page = project.and_then(|project| modrinth_page(section(one.place), &project.slug));
        if let Some(page) = page {
            let see = menu_entry("mine-page", "Modrinth에서 보기", IconName::Globe, {
                move |_, cx| cx.open_url(&page)
            });
            menu = menu.entry(see).split();
        }
        let (launcher, id) = (self.launcher.clone(), id.clone());
        let at_file = one.at.clone();
        let out = menu_entry("mine-out", "빼기", IconName::Trash, move |_, cx| {
            launcher.read(cx).desk().take_out_mine(&id, &at_file);
        });
        menu.entry(out.danger()).open(at, window, cx);
    }
}

/// The words over a part of the list.
fn group(high: Pixels) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(high)
        .flex()
        .items_center()
        .gap(size::CONTENT_ROW_GAP)
        .pl(size::CONTENT_ROW_PAD_X)
        // Its switch stands over those of the lines.
        .pr(size::CONTENT_ROW_PAD_X + size::CONTENT_ROW_GAP + size::ICON_BUTTON_SMALL)
        .text(text::CAPTION)
        .text_color(color::DIM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        own::{At, List, Mine},
        shown::{Doing, Of, Step},
    };

    fn id() -> Id {
        Id {
            host: [1; 32],
            server: "lab".into(),
        }
    }

    fn file(name: &str) -> File {
        File {
            place: Place::Mod,
            name: name.into(),
            title: name.into(),
            number: None,
            size: 1,
            sha512: [1; 64],
            must: false,
            from: Source::Host,
        }
    }

    fn mine(number: u64, name: &str) -> List {
        List {
            number,
            files: vec![Mine {
                at: At::new(Place::Mod, name),
                place: Place::Mod,
                name: name.into(),
                title: name.into(),
                number: None,
                project: None,
                on: true,
                bad: None,
                doubt: None,
            }],
            all_off: Vec::new(),
        }
    }

    fn shown() -> Shown {
        let pack = Pack {
            list: 1,
            memory_mb: 4096,
            jvm: Vec::new(),
            modpack: None,
            files: vec![file("a.jar")],
            left_out: 0,
            left_out_needed: false,
            needed_out: 0,
            unread_out: 0,
        };
        let of = Of {
            pack: Some(pack.into()),
            mine: mine(1, "b.jar").into(),
            ..Of::default()
        };
        let mut shown = Shown::default();
        shown.of.insert(id(), of);
        shown
    }

    #[test]
    fn lines_are_made_anew_only_when_something_in_them_changed() {
        let mut lines = Lines::default();
        let mut shown = shown();
        let first = lines.of(&shown, &id(), Place::Mod).unwrap();
        assert_eq!(first.rows.len(), 2);
        // A word of progress is none of theirs.
        shown.doing = Some(Doing {
            id: id(),
            step: Step::Preparing,
            plays: true,
            by_door: false,
            slow: false,
        });
        let next = lines.of(&shown.clone(), &id(), Place::Mod).unwrap();
        assert!(Rc::ptr_eq(&first, &next));
        // What is turned off, what the friend has and another tab each are.
        let of = shown.of.get_mut(&id()).unwrap();
        of.own.off.push((Place::Mod, "a.jar".into()));
        let turned = lines.of(&shown, &id(), Place::Mod).unwrap();
        assert!(!Rc::ptr_eq(&first, &turned));
        assert_eq!(turned.rows[1].on, Some(false));
        shown.of.get_mut(&id()).unwrap().mine = mine(2, "c.jar").into();
        let changed = lines.of(&shown, &id(), Place::Mod).unwrap();
        assert_eq!(changed.rows[0].name, "c.jar");
        let packs = lines.of(&shown, &id(), Place::ResourcePack).unwrap();
        assert!(packs.rows.is_empty());
    }

    #[test]
    fn the_lines_that_are_seen_are_those_that_every_line_would_tell() {
        for (servers, own) in [(0, 0), (0, 3), (3, 0), (1, 1), (40, 25)] {
            let places = Places { servers, own };
            for step in 0..300 {
                let from = size::CONTENT_ROW * (step as f32 / 3.) - size::CONTENT_ROW * 2.;
                let to = from + size::CONTENT_ROW * 7.5;
                let every = (0..servers + own).filter(|at| {
                    let top = places.top(*at);
                    top + size::CONTENT_ROW >= from && top <= to
                });
                let seen: Vec<usize> = places.between(from, to).collect();
                assert_eq!(seen, every.collect::<Vec<_>>(), "{servers} {own} {step}");
            }
        }
    }
}
