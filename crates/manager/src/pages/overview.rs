//! The overview of a server: the curve of the last minutes, the console with its
//! command line, who is on the server, and what to open after a crash.
//!
//! The page only reads [`AppModel`] and asks its backend.

use std::{path::PathBuf, time::Duration};

use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Point,
    Render, SharedString, Styled as _, Window, component::input::InputEvent, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    content::ChangeId,
    metrics::{MarkKind, Overview, Usage},
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, CurveMark, Dot, FULL_AT, IconName, InputState, WARN_AT, button, card, icon_button,
    recent, reveal, segmented, status_dot,
    tokens::{StyledText as _, color, motion, size, text},
    usage_curve,
};

use crate::{
    app::{AppModel, Line, Page, PeopleDemo, ServerView},
    messages::{explain, kind_of},
    open::Place,
    pages::{self, memory, people::menu as people_menu},
    shell::line,
};

mod command;
mod console;
mod plain;
mod players;

pub use crate::lan::lan_address;

use command::{Command, Typing};
use console::Log;
pub(crate) use plain::plain;
use players::Roster;

pub const TITLE: &str = "현황";

/// Stands where nothing was measured: no zero.
const NOTHING: &str = "—";
/// Stands where the value of a server that does not run would be.
const OFF: &str = "꺼짐";

/// What the curve is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Metric {
    Cpu,
    Memory,
}

impl Metric {
    fn name(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Memory => "메모리",
        }
    }

    /// A value in words.
    fn say(self, usage: Usage) -> String {
        match self {
            Metric::Cpu => format!("{:.0}%", usage.cpu),
            Metric::Memory => format!("{:.1} GB", gigabytes(usage.memory_mb)),
        }
    }

    /// Above which height the curve warns.
    fn limit(self) -> f32 {
        match self {
            Metric::Cpu => WARN_AT,
            Metric::Memory => FULL_AT,
        }
    }

    /// The height on the curve, in percent. `given` is the memory of the server in
    /// MB.
    fn height(self, usage: Usage, given: u32) -> f32 {
        match self {
            Metric::Cpu => usage.cpu,
            Metric::Memory => memory::height(usage.memory_mb, given),
        }
    }
}

/// What a mark under the curve is called.
fn mark_label(kind: &MarkKind) -> String {
    match kind {
        MarkKind::Joined(name) => format!("{} 접속", plain(name)),
        MarkKind::Crashed => "비정상 종료".to_string(),
        MarkKind::Backup { manual: false } => "자동 백업".to_string(),
        MarkKind::Backup { manual: true } => "수동 백업".to_string(),
    }
}

fn gigabytes(mb: u32) -> f32 {
    mb as f32 / 1024.
}

pub struct OverviewPage {
    model: Entity<AppModel>,
    /// The server the page shows.
    server: Option<String>,
    metric: Metric,
    /// How many seconds ago the curve points at.
    ago: Option<f64>,
    log: Log,
    /// The lines were not followed when the log last looked: the console was
    /// out of sight, and what the model has next may be far from what it had.
    log_away: bool,
    command: Command,
    roster: Roster,
    /// The number of the latest menu of a player that was asked for.
    menu_asked: u64,
}

impl OverviewPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| {
            page.sync(window, cx);
            cx.notify();
        })
        .detach();
        let mut page = OverviewPage {
            server: None,
            metric: Metric::Cpu,
            ago: None,
            log: Log::new(cx),
            log_away: false,
            command: Command::new(window, cx),
            roster: Roster::new(cx),
            menu_asked: 0,
            model,
        };
        page.sync(window, cx);
        page
    }

    /// Takes over what became of the chosen server.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let id = model.selected().map(|item| item.id.clone());
        let shown = model.page() == Page::Overview;
        let other = id != self.server;
        if other {
            self.server = id;
            // A menu that was asked for is of the server that was left.
            self.menu_asked += 1;
            self.log.clear();
            self.log_away = false;
            self.roster.clear();
            self.command = Command::new(window, cx);
            if let Some(id) = &self.server {
                self.model.update(cx, |model, _| model.stop_recall(id));
            }
        }
        // The curve is new when it is seen again, and nothing points at it.
        if other || !shown {
            self.ago = None;
        }
        let model = self.model.read(cx);
        let Some((item, view)) = model.selected().and_then(|item| Some((item, item.view()?)))
        else {
            return;
        };
        let typing = Typing::of(&view.state, model.busy_starting(&item.id));
        let kept = model.command_line(&item.id);
        let kept = kept.map(|kept| (kept.text().to_string(), kept.revision()));
        // While the console is out of sight the model holds no lines, and the
        // log keeps what it knew: where the reader was, and by which numbers.
        // The model holds the lines only of the console that is in front, and
        // follows them only while the window is seen. Meanwhile the log keeps
        // what it knew: where the reader was, and by which numbers.
        let follows = model.follows_console(&item.id);
        if model.holds_console(&item.id) {
            if self.log_away && follows {
                self.log.sync_back(&view.console);
            } else {
                self.log.sync(&view.console);
            }
        }
        self.log_away = !follows;
        self.roster.keep(&view.overview.players.names, window);
        self.command.set_typing(typing, window, cx);
        self.command.take_over(kept, window, cx);
        if shown {
            self.show_demo(window, cx);
        }
    }

    /// The keys of the list of those who are there.
    fn on_players_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names = self.model.read(cx).current();
        let names = names.map_or_else(Vec::new, |view| view.overview.players.names.clone());
        let (taken, menu) = self.roster.key(event, &names, window);
        if taken {
            cx.stop_propagation();
        }
        if let Some((name, place)) = menu {
            self.open_player_menu(name, place, window, cx);
        }
    }

    /// Opens the menu of one who is there, once the lists say what is to be said
    /// of them.
    fn open_player_menu(
        &mut self,
        name: String,
        place: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if let Some(view) = self.model.read(cx).current() {
            // The keyboard goes on from the one the mouse was last on.
            self.roster.point_at(&name, &view.overview.players.names);
            cx.notify();
        }
        self.menu_asked += 1;
        let asked = self.menu_asked;
        let people = self.model.read(cx).backend().people(&server);
        cx.spawn_in(window, async move |page, cx| {
            let people = people.await;
            let _ = page.update_in(cx, |page, window, cx| {
                // Not over the menu of another one that was asked for since.
                let shown = page.model.read(cx).page() == Page::Overview;
                if page.menu_asked != asked || page.server.as_ref() != Some(&server) || !shown {
                    return;
                }
                match people {
                    Ok(people) => {
                        let mut persons = people.persons.iter();
                        if let Some(person) = persons.find(|p| p.online && p.name == name) {
                            people_menu::open(
                                &page.model,
                                &server,
                                person,
                                &people.unread,
                                place,
                                window,
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot read the players");
                        page.model.update(cx, |model, cx| {
                            model.fail("접속자를 읽지 못했습니다", vec![explain(&error)], cx);
                        });
                    }
                }
            });
        })
        .detach();
    }

    /// Opens the menu of the first of them, for a picture of `--demo`.
    fn show_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).people_demo() != Some(PeopleDemo::Overview) {
            return;
        }
        let current = self.model.read(cx).current();
        let Some(name) = current.and_then(|view| view.overview.players.names.first().cloned())
        else {
            return;
        };
        self.model.update(cx, |model, _| model.take_people_demo());
        // Once the lines are drawn and the window has its size, so that the menu
        // has its place.
        cx.spawn_in(window, async move |page, cx| {
            cx.background_executor().timer(motion::TOAST / 4).await;
            let _ = page.update_in(cx, |page, window, cx| {
                if let Some(place) = page.roster.first_place() {
                    page.open_player_menu(name, place, window, cx);
                }
            });
        })
        .detach();
    }

    fn on_input(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => self.submit(cx),
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                if let Some(id) = &self.server {
                    self.model
                        .update(cx, |model, cx| model.type_command(id, text, cx));
                }
            }
            InputEvent::Focus | InputEvent::Blur => cx.notify(),
        }
    }

    /// What can be opened after a server ended by itself.
    fn crash_banner(
        &self,
        id: &str,
        code: Option<i32>,
        report: Option<PathBuf>,
        change: Option<ChangeId>,
    ) -> AnyElement {
        let open = |place: Place| {
            let (model, id) = (self.model.clone(), id.to_string());
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let place = place.clone();
                model.update(cx, |model, cx| model.open_place(&id, place, cx));
            }
        };
        let code = code.map_or_else(String::new, |code| format!(" (종료 코드 {code})"));
        card()
            .flex_none()
            .flex()
            .flex_col()
            .gap(size::CONTROL_GAP)
            .px(size::CURVE_CARD_PAD_X)
            .py(size::CURVE_CARD_PAD_TOP)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(size::CHIP_GAP)
                    .child(status_dot(Dot::Fail))
                    .child(
                        div()
                            .text(text::HEADING)
                            .child(line("crash-title", "서버가 갑자기 꺼졌습니다")),
                    ),
            )
            .child(div().text_color(color::DIM).child(line(
                "crash-fix",
                format!("마지막 기록을 확인하고 문제를 고친 뒤 [켜기]를 누르세요.{code}"),
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(size::ACTIONS_GAP)
                    .child(
                        button("crash-logs", "기록 폴더 열기", BtnStyle::Secondary)
                            .icon(IconName::FolderOpen)
                            .on_click(open(Place::Logs)),
                    )
                    .when_some(change, |this, change| {
                        let (model, id) = (self.model.clone(), id.to_string());
                        this.child(
                            button("crash-take-back", "바꾼 것 되돌리기", BtnStyle::Secondary)
                                .icon(IconName::Undo2)
                                .on_click(move |_, _, cx| {
                                    let change = change.clone();
                                    model.update(cx, |model, cx| {
                                        model.take_back_change(&id, change, cx);
                                    });
                                }),
                        )
                    })
                    .when_some(report, |this, report| {
                        this.child(
                            button("crash-report", "오류 보고서 열기", BtnStyle::Secondary)
                                .icon(IconName::FileText)
                                .on_click(open(Place::CrashReport(report))),
                        )
                        .child(
                            button("crash-folder", "보고서 폴더 열기", BtnStyle::Secondary)
                                .icon(IconName::Folder)
                                .on_click(open(Place::CrashReports)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The value now, or that of the step pointed at, and the curve.
    fn curve_card(
        &self,
        id: &str,
        view: &Reading,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let metric = self.metric;
        let given = view.memory_mb;
        let recent = recent(view.span.as_secs_f64());
        let live = !view.state.is_off();
        let now = match view.overview.usage {
            _ if !live => OFF.to_string(),
            Some(usage) => metric.say(usage),
            None => NOTHING.to_string(),
        };
        let past = pages::past(&view.overview, view.span, |usage| {
            Some(metric.height(usage, given))
        });
        let history = view.overview.history.clone();
        let say_at = move |point: usize| history.get(point).map(|of| metric.say(of.usage));
        // Pointing at now is as pointing at nothing.
        let pointed = self.ago.map(|ago| past.pointing(ago));
        let pointed = pointed.and_then(|at| Some((at, pages::ago(at)?)));
        let (value, note) = match pointed {
            Some((at, ago)) => (
                at.point
                    .and_then(&say_at)
                    .unwrap_or_else(|| NOTHING.to_string()),
                ago,
            ),
            None => (now.clone(), recent.clone()),
        };

        let highest = view
            .overview
            .lately(view.span)
            .map(|of| of.usage)
            .max_by(|a, b| {
                let height = |usage: &Usage| metric.height(*usage, given);
                height(a).total_cmp(&height(b))
            })
            .map_or_else(
                || "기록 없음".to_string(),
                |usage| format!("최고 {}", metric.say(usage)),
            );
        let name = format!("{} {recent}, 지금 {now}, {highest}", metric.name());
        let say = move |at| pages::say_pointed(at, &now, &say_at);
        let from = view.overview.history_now.saturating_sub(view.span);
        let marks: Vec<CurveMark> = view
            .overview
            .marks
            .iter()
            .filter(|mark| mark.at >= from)
            .map(|mark| CurveMark {
                at: mark.at.as_secs_f64(),
                label: mark_label(&mark.kind).into(),
            })
            .collect();
        // The row for them is there also while there are none, so that nothing
        // moves when the first one comes.
        let bare = marks.is_empty();

        let page = cx.entity().downgrade();
        let curve = usage_curve(
            SharedString::from(format!("usage-{id}")),
            past,
            Some(metric.limit()),
            marks,
        )
        // Another metric and a new run are other curves, which are shown at once.
        .moves(format!("{}-{}", metric.name(), view.overview.history_run))
        .walk(name, say)
        .on_hover(move |ago, _, cx| {
            let _ = page.update(cx, |page, cx| {
                page.ago = ago;
                cx.notify();
            });
        });
        let choice = segmented(
            "metric",
            &[Metric::Cpu.name(), Metric::Memory.name()],
            usize::from(metric == Metric::Memory),
        )
        .name("그래프")
        .on_select({
            let page = cx.entity().downgrade();
            move |ix, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.metric = if ix == 0 { Metric::Cpu } else { Metric::Memory };
                    cx.notify();
                });
            }
        });
        card()
            .flex_none()
            .px(size::CURVE_CARD_PAD_X)
            .pt(size::CURVE_CARD_PAD_TOP)
            .pb(size::CURVE_CARD_PAD_BOTTOM)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .mb(size::CURVE_HEAD_BELOW)
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(size::READOUT_GAP)
                            .child(
                                div()
                                    .text(text::NUMBER)
                                    .tabular()
                                    .child(line("readout", value)),
                            )
                            .child(
                                div()
                                    .text(text::CAPTION)
                                    .text_color(color::DIM)
                                    .child(line("readout-note", note)),
                            ),
                    )
                    .child(choice),
            )
            .child(curve)
            .when(bare, |this| this.child(div().h(size::CURVE_MARKS)))
    }
}

/// What the page needs of the chosen server, copied out of the model.
struct Reading {
    state: RunState,
    overview: Overview,
    /// How far back the curve reaches.
    span: Duration,
    memory_mb: u32,
}

impl Reading {
    fn of(view: &ServerView, span: Duration) -> Reading {
        Reading {
            state: view.state.clone(),
            overview: view.overview.clone(),
            span,
            memory_mb: view.config.memory_mb,
        }
    }
}

impl Render for OverviewPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let span = model.span();
        let view = model.current().map(|view| Reading::of(view, span));
        let (Some(id), Some(view)) = (self.server.clone(), view) else {
            return div().into_any_element();
        };
        let banner = match &view.state {
            RunState::Crashed { code, report } => {
                let change = self.model.read(cx).failed_change(&id).cloned();
                Some((*code, report.clone(), change))
            }
            _ => None,
        };
        // Where there is little height, the lines that say why it ended have
        // it; the curve is on the performance page.
        let short = window.viewport_size().height < size::SHORT_BELOW;
        let crowded = banner.is_some() && short;
        let curve = if crowded {
            // One that is not there cannot say that it was left.
            self.ago = None;
            None
        } else {
            Some(self.curve_card(&id, &view, cx))
        };
        let (page, of) = (cx.entity(), id.clone());
        // They change places at once: what is below would go up and back.
        let banner = if short {
            banner.map(|(code, report, change)| self.crash_banner(&id, code, report, change))
        } else {
            let banner = reveal(
                format!("banner-{id}"),
                banner,
                move |(code, report, change), _, cx| {
                    page.read(cx).crash_banner(&of, code, report, change)
                },
            );
            Some(banner.gap(size::CARD_GAP).into_any_element())
        };
        let log = self.log.view(self.model.clone(), id.clone(), window, cx);
        let command = self.command_line(window, cx);
        let busy = {
            let model = self.model.read(cx);
            let names = view.overview.players.names.iter();
            names
                .map(|name| model.player_doing(&id, &Line::Player(name.clone())))
                .collect::<Vec<_>>()
        };
        let players = self
            .roster
            .view(&id, &view.state, &view.overview.players, &busy, window, cx);
        let logs = {
            let model = self.model.clone();
            let id = id.clone();
            icon_button("open-logs", IconName::FolderOpen, "기록 폴더 열기")
                .small()
                .on_click(move |_, _, cx| {
                    model.update(cx, |model, cx| model.open_place(&id, Place::Logs, cx));
                })
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(size::CARD_GAP)
            .children(banner)
            .children(curve)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(size::CARD_GAP)
                    .child(
                        card()
                            .flex_1()
                            .relative()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(log)
                            .child(command)
                            .child(
                                div()
                                    .absolute()
                                    .top(size::CONSOLE_BUTTON_INSET)
                                    .right(size::CONSOLE_BUTTON_INSET)
                                    .child(logs),
                            ),
                    )
                    .child(players),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_named_under_the_curve_by_its_kind() {
        let named = |manual| mark_label(&MarkKind::Backup { manual });
        assert_eq!(named(false), "자동 백업");
        assert_eq!(named(true), "수동 백업");
    }
}
