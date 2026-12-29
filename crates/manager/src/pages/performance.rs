//! What the chosen server uses of processor, memory, disk and network, now and
//! in the last minutes: four cards of one size.
//!
//! The page only reads [`AppModel`]. Sizes of files, folders and drives are
//! counted in 1024, as Explorer does, and memory too, as it is set; rates and
//! amounts of the network in thousands.

use std::time::Duration;

use gpui_kit::{
    AnyElement, Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Rgba, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    metrics::{FolderSize, Net, Overview, Usage},
    model::ServerKind,
    net_agent::{NetState, NoNet},
};
use mcsm_ui::{
    BtnStyle, FULL_AT, Pointing, Scale, WARN_AT, button, card, recent, split_bar,
    tokens::{StyledText as _, color, radius, size as sizes, text},
    usage_curve,
    usage_curve::UsageCurve,
};

use crate::{
    app::{AppModel, Page, ServerView},
    pages::{self, memory},
    shell::line,
};

pub const TITLE: &str = "성능";

/// Stands where nothing was measured: no zero.
const NOTHING: &str = "—";
/// Stands where the value of a server that does not run would be.
const OFF: &str = "꺼짐";
/// The network's curve reaches no less far than this many bytes a second.
const MIN_NET_TOP: f32 = 1_000_000.;

/// A rate of the network, such as "640 KB/s" or "1.8 MB/s". Counted in
/// thousands, and short however fast: it says no more than "999 GB/s".
pub fn rate(bytes_per_s: u64) -> String {
    let kb = bytes_per_s as f64 / 1e3;
    if kb.round() < 1000. {
        return format!("{kb:.0} KB/s");
    }
    let mb = kb / 1e3;
    let (value, unit) = if mb.round() < 1000. {
        (mb, "MB/s")
    } else {
        // No server gets there, so only the width counts.
        ((mb / 1e3).min(999.), "GB/s")
    };
    if value < 99.95 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

/// The size of a file, a folder or a drive's room, such as "310 MB" or "2.4 GB",
/// counted in 1024 as Explorer does.
pub fn file_size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.;
    let mb = kb / 1024.;
    let gb = mb / 1024.;
    if bytes > 0 && kb < 1. {
        "1 KB".into()
    } else if kb.round() < 1024. {
        format!("{kb:.0} KB")
    } else if mb.round() < 1024. {
        format!("{mb:.0} MB")
    } else if gb < 99.95 {
        format!("{gb:.1} GB")
    } else {
        format!("{gb:.0} GB")
    }
}

/// An amount of the network, such as "240 MB" or "1.8 GB", counted in thousands.
pub fn traffic_size(bytes: u64) -> String {
    let kb = bytes as f64 / 1e3;
    let mb = kb / 1e3;
    let gb = mb / 1e3;
    if bytes > 0 && kb < 1. {
        "1 KB".into()
    } else if kb.round() < 1000. {
        format!("{kb:.0} KB")
    } else if mb.round() < 1000. {
        format!("{mb:.0} MB")
    } else if gb < 99.95 {
        format!("{gb:.1} GB")
    } else {
        format!("{gb:.0} GB")
    }
}

/// An amount of which some was lost: the least there was, so rounded down to
/// what is written.
fn at_least(bytes: u64) -> String {
    match bytes {
        0 => "0 KB 이상".into(),
        // There is not one whole KB to be at least.
        1..1_000 => "1 KB 미만".into(),
        1_000..1_000_000 => format!("{} KB 이상", bytes / 1_000),
        1_000_000..1_000_000_000 => format!("{} MB 이상", bytes / 1_000_000),
        1_000_000_000..100_000_000_000 => {
            let tenths = bytes / 100_000_000;
            format!("{}.{} GB 이상", tenths / 10, tenths % 10)
        }
        _ => format!("{} GB 이상", bytes / 1_000_000_000),
    }
}

/// The top of the network's curve: 1, 2 or 5 times a power of ten that holds the
/// highest rate of the last `span`, and at least 1 MB/s. So a new value moves the
/// scale only when it passes such a step.
pub fn net_top(overview: &Overview, span: Duration) -> f32 {
    let highest = overview
        .lately(span)
        .filter_map(|of| of.usage.net)
        .map(|net| net.up.max(net.down))
        .max()
        .unwrap_or(0) as f32;
    let mut decade = MIN_NET_TOP;
    loop {
        for times in [1., 2., 5.] {
            if highest <= decade * times {
                return decade * times;
            }
        }
        decade *= 10.;
    }
}

fn gigabytes(mb: u32) -> f32 {
    mb as f32 / 1024.
}

/// What a curve is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Metric {
    Cpu,
    Memory,
    Net,
}

impl Metric {
    fn id(self) -> &'static str {
        match self {
            Metric::Cpu => "cpu",
            Metric::Memory => "memory",
            Metric::Net => "net",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Memory => "메모리",
            Metric::Net => "네트워크",
        }
    }
}

/// What the page needs of the chosen server, copied out of the model.
struct Reading {
    /// Whether it has a process.
    live: bool,
    /// Whether this app runs it, and so can measure it.
    ours: bool,
    overview: Overview,
    /// How far back the curves reach.
    span: Duration,
    memory_mb: u32,
    kind: ServerKind,
}

impl Reading {
    fn of(view: &ServerView, span: Duration) -> Reading {
        Reading {
            live: !view.state.is_off(),
            ours: view.state.is_ours(),
            overview: view.overview.clone(),
            span,
            memory_mb: view.config.memory_mb,
            kind: view.config.kind,
        }
    }

    /// "최근 5분", or how long the curves are.
    fn recent(&self) -> String {
        recent(self.span.as_secs_f64())
    }

    /// Why its network is not measured, if it has a process and that is so.
    fn unsupported(&self) -> Option<NoNet> {
        match self.overview.net {
            NetState::Unsupported(why) if self.live => Some(why),
            _ => None,
        }
    }

    /// What `say` tells of the value now.
    fn now(&self, say: impl Fn(Usage) -> String) -> String {
        match self.overview.usage {
            _ if !self.live => OFF.into(),
            Some(usage) => say(usage),
            None => NOTHING.into(),
        }
    }

    /// What `say` tells of the reading pointed at, or that there is nothing of it.
    fn then(&self, at: Pointing, say: impl Fn(Usage) -> Option<String>) -> String {
        at.point
            .and_then(|point| self.overview.history.get(point))
            .and_then(|of| say(of.usage))
            .unwrap_or_else(|| NOTHING.into())
    }

    /// What is pointed at on a curve that points at `ago`, and when that was.
    /// Pointing at now is as pointing at nothing.
    fn pointed(&self, ago: Option<f64>) -> Option<(Pointing, String)> {
        let at = pages::past(&self.overview, self.span, |_| None).pointing(ago?);
        Some((at, pages::ago(at)?))
    }
}

pub struct PerformancePage {
    model: Entity<AppModel>,
    /// The server the page shows.
    server: Option<String>,
    /// How many seconds ago each curve points at, by [`Metric`]. Only the card of
    /// that curve tells of it.
    pointed: [Option<f64>; 3],
}

impl PerformancePage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |page, _, cx| {
            page.sync(cx);
            cx.notify();
        })
        .detach();
        let mut page = PerformancePage {
            model,
            server: None,
            pointed: [None; 3],
        };
        page.sync(cx);
        page
    }

    /// Lets go of the times pointed at when the curves are others, or are seen
    /// again.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let id = model.selected().map(|item| item.id.clone());
        // The network's curve makes room for the reason why there is none, and
        // one that is gone cannot say that it was left.
        let gone = model
            .current()
            .is_some_and(|view| Reading::of(view, model.span()).unsupported().is_some());
        if gone {
            self.pointed[Metric::Net as usize] = None;
        }
        if id != self.server || model.page() != Page::Performance {
            self.pointed = [None; 3];
        }
        self.server = id;
    }

    /// A curve says how many seconds ago it points at, or that it points at none.
    fn point(&mut self, metric: Metric, ago: Option<f64>, cx: &mut Context<Self>) {
        self.pointed[metric as usize] = ago;
        cx.notify();
    }

    /// Makes a curve take the height that is left, and tell what it points at.
    fn pointing(&self, metric: Metric, curve: UsageCurve, cx: &mut Context<Self>) -> UsageCurve {
        let page = cx.entity().downgrade();
        curve.fill().on_hover(move |ago, _, cx| {
            let _ = page.update(cx, |page, cx| page.point(metric, ago, cx));
        })
    }

    /// The card of CPU or memory.
    fn usage_card(
        &self,
        metric: Metric,
        server: &str,
        reading: &Reading,
        short: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let given = reading.memory_mb;
        let say = move |usage: Usage| match metric {
            Metric::Cpu => format!("{:.0}%", usage.cpu),
            _ => format!("{:.1} GB", gigabytes(usage.memory_mb)),
        };
        // In percent: of the PC for the CPU, of what the server may take else.
        let height = move |usage: Usage| match metric {
            Metric::Cpu => usage.cpu,
            _ => memory::height(usage.memory_mb, given),
        };
        let past = pages::past(&reading.overview, reading.span, |usage| Some(height(usage)));
        let now = reading.now(say);
        let pointed = reading.pointed(self.pointed[metric as usize]);
        let (value, note) = match pointed {
            Some((at, ago)) => (reading.then(at, |usage| Some(say(usage))), ago),
            None => (now.clone(), reading.recent()),
        };

        let highest = reading
            .overview
            .lately(reading.span)
            .map(|of| of.usage)
            .max_by(|a, b| height(*a).total_cmp(&height(*b)))
            .map_or_else(
                || "기록 없음".into(),
                |usage| format!("최고 {}", say(usage)),
            );
        let name = format!(
            "{} {}, 지금 {now}, {highest}",
            metric.title(),
            reading.recent()
        );
        let history = reading.overview.history.clone();
        let spoken = move |at| {
            let value = |point: usize| history.get(point).map(|of| say(of.usage));
            pages::say_pointed(at, &now, value)
        };
        let warn = match metric {
            Metric::Cpu => WARN_AT,
            _ => FULL_AT,
        };
        let curve = usage_curve(curve_id(metric, server), past, Some(warn), Vec::new());
        let curve = moving(curve, &reading.overview).walk(name, spoken);
        let curve = self.pointing(metric, curve, cx);

        let (line_id, sentence) = match metric {
            Metric::Cpu => ("cpu-line", highest_line(reading)),
            _ => ("memory-line", free_memory_line(reading)),
        };
        let (value_id, note_id, title_id, card_id) = match metric {
            Metric::Cpu => ("cpu-now", "cpu-note", "cpu-title", "cpu-card"),
            _ => ("memory-now", "memory-note", "memory-title", "memory-card"),
        };
        frame(card_id, short)
            .child(head(title_id, metric.title(), note_id, note))
            .child(large(value_id, value))
            .child(curve)
            .child(sentence_below(line_id, sentence, color::DIM, short))
    }

    fn disk_card(&self, reading: &Reading, short: bool) -> impl IntoElement + use<> {
        let space = reading.overview.space;
        // All zero until the folder has been counted once.
        let counted = space.folder != FolderSize::default();
        let parts = parts(space.folder, reading.kind);
        let total = parts.iter().map(|(bytes, _)| bytes).sum();
        let value = if counted {
            file_size(total)
        } else {
            "세는 중".into()
        };
        let (free, tone) = drive_line(space.drive_free);
        frame("disk-card", short)
            .child(head(
                "disk-title",
                "디스크",
                "disk-note",
                "서버 폴더 크기".into(),
            ))
            .child(large("disk-now", value))
            .when(counted, |this| {
                this.child(split_bar(&parts).sizes(file_size).compact(short))
            })
            .child(sentence_below("disk-line", free, tone, short))
    }

    fn net_card(
        &self,
        server: &str,
        reading: &Reading,
        (short, narrow): (bool, bool),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let why = reading.unsupported();
        // Why there are no numbers is said of now.
        let pointed = reading
            .pointed(self.pointed[Metric::Net as usize])
            .filter(|_| why.is_none());
        let note = match &pointed {
            Some((_, ago)) => format!("이 서버, {ago}"),
            None => "이 서버".into(),
        };
        let card = frame("net-card", short).child(head("net-title", "네트워크", "net-note", note));
        let state = reading.overview.net;
        if let Some(why) = why {
            return card.child(self.unsupported(why));
        }

        let rates = match state {
            _ if !reading.live => None,
            // That of the last reading, as the end of the curve is.
            NetState::Measuring { .. } => Some(reading.overview.usage.and_then(|usage| usage.net)),
            _ => None,
        };
        let value = match (pointed, rates) {
            (Some((at, _)), _) => {
                let then = |pick: fn(Net) -> u64| {
                    reading.then(at, |usage| usage.net.map(|net| rate(pick(net))))
                };
                two_values(then(|net| net.up), then(|net| net.down), narrow)
            }
            (None, Some(now)) => {
                let say = |pick: fn(Net) -> u64| {
                    now.map_or_else(|| NOTHING.into(), |net| rate(pick(net)))
                };
                two_values(say(|net| net.up), say(|net| net.down), narrow)
            }
            (None, None) => {
                let word = match (reading.live, reading.ours) {
                    (true, true) => "재는 중",
                    (true, false) => NOTHING,
                    (false, _) => OFF,
                };
                large("net-now", word.into()).into_any_element()
            }
        };

        let of = |pick: fn(Net) -> u64| {
            pages::past(&reading.overview, reading.span, |usage| {
                usage.net.map(|net| pick(net) as f32)
            })
        };
        let now = match rates {
            _ if !reading.live => OFF.into(),
            Some(Some(net)) => both(net),
            Some(None) => NOTHING.into(),
            None if !reading.ours => NOTHING.into(),
            None => "재는 중".into(),
        };
        let highest = reading
            .overview
            .lately(reading.span)
            .filter_map(|of| of.usage.net)
            .reduce(|a, b| Net {
                up: a.up.max(b.up),
                down: a.down.max(b.down),
            })
            .map_or_else(|| "기록 없음".into(), |net| format!("최고 {}", both(net)));
        let name = format!("네트워크 {}, 지금 {now}, {highest}", reading.recent());
        let history = reading.overview.history.clone();
        let spoken = move |at| {
            let value = |point: usize| history.get(point)?.usage.net.map(both);
            pages::say_pointed(at, &now, value)
        };
        let scale = Scale::Auto {
            min_top: net_top(&reading.overview, reading.span),
        };
        let id = curve_id(Metric::Net, server);
        let curve = usage_curve(id, of(|net| net.up), None, Vec::new())
            .second(of(|net| net.down))
            .scale(scale)
            .walk(name, spoken);
        let curve = moving(curve, &reading.overview);
        let curve = self.pointing(Metric::Net, curve, cx);

        let sums = match state {
            NetState::Measuring {
                total, complete, ..
            } if reading.live => {
                // What was lost is not in them, so they are the least there was.
                let say = if complete { traffic_size } else { at_least };
                Some(format!(
                    "켠 뒤로 보낸 양 {}, 받은 양 {}",
                    say(total.up),
                    say(total.down)
                ))
            }
            _ => None,
        };
        card.child(value)
            .child(curve)
            .children(sums.map(|sums| sentence_below("net-line", sums, color::DIM, short)))
    }

    /// Why there are no numbers, and what can be done about it.
    fn unsupported(&self, why: NoNet) -> Div {
        let (text, fix) = match why {
            NoNet::Java => (
                "이 Java로는 잴 수 없습니다. Adoptium으로 바꾸면 보입니다",
                Some("Java 바꾸기"),
            ),
            NoNet::Options => (
                "이 서버의 Java 옵션과 함께 쓸 수 없어 재지 못합니다",
                Some("Java 옵션 바꾸기"),
            ),
            NoNet::Failed => (
                "이번에는 재지 못했습니다. 서버를 다시 켜면 다시 잽니다",
                None,
            ),
        };
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(sizes::DIALOG_GAP)
            .mt(sizes::PERF_VALUE_BELOW)
            .child(line("net-why", text))
            .children(fix.map(|label| {
                let model = self.model.clone();
                button("net-fix", label, BtnStyle::Secondary)
                    .on_click(move |_, _, cx| open_run_settings(&model, cx))
            }))
    }
}

/// The curve moves to what is read next, unless that is of another run.
fn moving(curve: UsageCurve, overview: &Overview) -> UsageCurve {
    curve.moves(overview.history_run.to_string())
}

/// The curves of another server are other curves.
fn curve_id(metric: Metric, server: &str) -> SharedString {
    format!("perf-{}-{server}", metric.id()).into()
}

/// Opens where the server's Java and its options are chosen.
fn open_run_settings(model: &Entity<AppModel>, cx: &mut gpui_kit::App) {
    model.update(cx, |model, cx| model.open_run_settings(cx));
}

/// Sent and received, as they are read aloud.
fn both(net: Net) -> String {
    format!("보내기 {}, 받기 {}", rate(net.up), rate(net.down))
}

/// The highest value and when it was, the latest of those that are as high.
fn highest_line(reading: &Reading) -> String {
    let overview = &reading.overview;
    let highest = overview
        .lately(reading.span)
        .max_by(|a, b| a.usage.cpu.total_cmp(&b.usage.cpu));
    let Some(highest) = highest else {
        return "아직 기록이 없습니다".into();
    };
    let ago = overview.history_now.saturating_sub(highest.at);
    let ago = match ago.as_secs_f32().round() as u32 {
        0 => "방금".into(),
        seconds => pages::time_ago(seconds),
    };
    format!("가장 높았을 때 {:.0}%, {ago}", highest.usage.cpu)
}

fn free_memory_line(reading: &Reading) -> String {
    match reading.overview.space.pc_memory_free_mb {
        0 => "이 PC의 남은 메모리는 아직 알 수 없습니다".into(),
        free => format!("이 PC에는 {:.1} GB가 남아 있습니다", gigabytes(free)),
    }
}

/// What is said of the room on the drive, and in which color: a full one warns.
fn drive_line(free: Option<u64>) -> (String, Rgba) {
    match free {
        None => (
            "드라이브의 남은 공간은 아직 알 수 없습니다".into(),
            color::DIM,
        ),
        Some(free) => (
            format!("드라이브에 {}가 남아 있습니다", file_size(free)),
            if free == 0 { color::WAIT } else { color::DIM },
        ),
    }
}

/// The parts of the folder that hold something, with their names.
fn parts(folder: FolderSize, kind: ServerKind) -> Vec<(u64, SharedString)> {
    let content = match kind {
        ServerKind::Fabric | ServerKind::Forge | ServerKind::NeoForge | ServerKind::Quilt => "모드",
        ServerKind::Arclight => "모드와 플러그인",
        ServerKind::Vanilla | ServerKind::Paper | ServerKind::Spigot | ServerKind::Purpur => {
            "플러그인"
        }
    };
    [
        (folder.world, "월드"),
        (folder.server, "서버 파일"),
        (folder.content, content),
        (folder.logs, "기록"),
        (folder.other, "그 밖"),
    ]
    .into_iter()
    .filter(|(bytes, _)| *bytes > 0)
    .map(|(bytes, name)| (bytes, name.into()))
    .collect()
}

/// One of the four cards.
fn frame(id: &'static str, short: bool) -> impl gpui_kit::ParentElement + IntoElement + use<> {
    card()
        .id(id)
        .test_support()
        .flex_1()
        .flex()
        .flex_col()
        .px(sizes::CURVE_CARD_PAD_X)
        .map(|this| {
            if short {
                this.py(sizes::PERF_SHORT_PAD_Y)
            } else {
                this.pt(sizes::CURVE_CARD_PAD_TOP)
                    .pb(sizes::PERF_PAD_BOTTOM)
            }
        })
}

/// The title of a card, and at its right what its values are of.
fn head(title_id: &'static str, title: &'static str, note_id: &'static str, note: String) -> Div {
    div()
        .flex()
        .justify_between()
        .items_baseline()
        .child(div().text(text::HEADING).child(line(title_id, title)))
        .child(
            div()
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(line(note_id, note)),
        )
}

/// The row of the large value, which is as high whatever it holds.
fn value_row() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(text::NUMBER.line)
        .mt(sizes::PERF_VALUE_ABOVE)
        .mb(sizes::PERF_VALUE_BELOW)
        .text(text::NUMBER)
        .tabular()
        .whitespace_nowrap()
}

fn large(id: &'static str, value: String) -> Div {
    value_row().child(line(id, value))
}

/// Sent and received, each behind the dot of its curve and its name. In a
/// narrow card the two values are smaller, so that both fit.
fn two_values(up: String, down: String, narrow: bool) -> AnyElement {
    let one = |dot: Rgba, name_id, name: &'static str, id, value: String| {
        div()
            .flex()
            .items_center()
            .gap(sizes::LEGEND_ITEM_GAP)
            .child(
                div()
                    .size(sizes::DOT)
                    .flex_none()
                    .rounded(radius::ROUND)
                    .bg(dot),
            )
            .child(
                div()
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(line(name_id, name)),
            )
            .child(
                div()
                    .when(narrow, |this| this.text(text::HEADING))
                    .child(line(id, value)),
            )
    };
    value_row()
        .gap(if narrow {
            sizes::LEGEND_GAP_NARROW
        } else {
            sizes::LEGEND_GAP
        })
        .child(one(color::BAR, "net-up-name", "보내기", "net-up", up))
        .child(one(color::DIM, "net-down-name", "받기", "net-down", down))
        .into_any_element()
}

fn sentence_below(id: &'static str, sentence: String, tone: Rgba, short: bool) -> Div {
    div()
        .mt(if short {
            sizes::PERF_SHORT_LINE_ABOVE
        } else {
            sizes::PERF_LINE_ABOVE
        })
        .text(text::CAPTION)
        .text_color(tone)
        .child(line(id, sentence))
}

impl Render for PerformancePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let found = model
            .selected()
            .and_then(|item| Some((item.id.clone(), Reading::of(item.view()?, model.span()))));
        let Some((id, reading)) = found else {
            return div().into_any_element();
        };
        let window_size = window.viewport_size();
        let short = window_size.height < sizes::SHORT_BELOW;
        let narrow = window_size.width < sizes::PERF_NARROW_BELOW;
        // Two rows share the height of the page.
        let row = || div().flex().flex_1().gap(sizes::CARD_GAP);
        let cpu = self.usage_card(Metric::Cpu, &id, &reading, short, cx);
        let memory = self.usage_card(Metric::Memory, &id, &reading, short, cx);
        let disk = self.disk_card(&reading, short);
        let net = self.net_card(&id, &reading, (short, narrow), cx);
        // Scrolls only if the text takes more room than it usually does.
        div()
            .id("performance")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(sizes::CARD_GAP)
            .overflow_y_scroll()
            .child(row().child(cpu).child(memory))
            .child(row().child(disk).child(net))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_drive_warns() {
        assert_eq!(drive_line(Some(0)).1, color::WAIT);
        assert_eq!(drive_line(Some(1)).1, color::DIM);
        assert_eq!(drive_line(None).1, color::DIM);
    }
}
