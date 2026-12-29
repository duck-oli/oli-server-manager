//! The console of the chosen server and its command line. Only the lines that
//! can be seen are laid out.

use std::{
    collections::VecDeque,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, FollowMode, InteractiveElement as _,
    IntoElement, KeyDownEvent, ListAlignment, ListOffset, ListState, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div, list,
    prelude::FluentBuilder as _, px,
};
use mcsm_core::run::{ConsoleLine, Level, message_of};
use mcsm_ui::{
    focus_mark,
    tokens::{StyledText as _, color, radius, size, text},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
};

use super::{OverviewPage, plain::plain};
use crate::{app::AppModel, shell};

/// The lines on the screen and where the user is in them.
pub(super) struct Log {
    list: ListState,
    /// The first and the last line the list was told of, by their numbers.
    shown: Option<(u64, u64)>,
    focus: FocusHandle,
}

impl Log {
    pub(super) fn new(cx: &mut App) -> Log {
        // Rows this far beyond the edges are measured too: a small, fixed number.
        let list = ListState::new(0, ListAlignment::Top, size::CONSOLE_OVERDRAW);
        list.set_follow_mode(FollowMode::Tail);
        Log {
            list,
            shown: None,
            focus: cx.focus_handle(),
        }
    }

    /// Forgets the lines, such as those of another server.
    pub(super) fn clear(&mut self) {
        self.list.reset(0);
        self.shown = None;
        self.follow();
    }

    /// Goes to the newest line and stays with those to come.
    pub(super) fn follow(&self) {
        self.list.set_follow_mode(FollowMode::Tail);
    }

    /// Tells the list what became of the lines: some came, the oldest went, or
    /// all were read anew. One who reads further up stays where they are as long
    /// as their line is there.
    pub(super) fn sync(&mut self, lines: &VecDeque<ConsoleLine>) {
        let now = lines.front().zip(lines.back());
        let now = now.map(|(first, last)| (first.seq, last.seq));
        let known = self.shown;
        self.shown = now;
        let Some((first, last)) = now else {
            if known.is_some() {
                self.list.reset(0);
                self.follow();
            }
            return;
        };
        // The numbers have no holes, so they tell which lines are which.
        let counted = last - first + 1 == lines.len() as u64;
        match known {
            Some((old_first, old_last))
                if counted && first >= old_first && first <= old_last && last >= old_last =>
            {
                let gone = (first - old_first) as usize;
                if gone > 0 {
                    self.list.splice(0..gone, 0);
                }
                let came = (last - old_last) as usize;
                if came > 0 {
                    let end = self.list.item_count();
                    self.list.splice(end..end, came);
                }
            }
            _ => {
                self.list.reset(lines.len());
                self.follow();
            }
        }
    }

    /// As [`Self::sync`], for lines that are back after they were out of sight.
    /// What came and went meanwhile is taken as if it had been seen to come and
    /// go: also when none of the lines that were known is left, where a console
    /// that is read anew while it is seen begins at its end.
    pub(super) fn sync_back(&mut self, lines: &VecDeque<ConsoleLine>) {
        let now = lines.front().zip(lines.back());
        let now = now.map(|(first, last)| (first.seq, last.seq));
        if let (Some((_, old_last)), Some((first, last))) = (self.shown, now)
            && last - first + 1 == lines.len() as u64
            && first > old_last
        {
            // Whoever followed the newest ones still does. Whoever read among
            // the lines that are gone is at the oldest one now: the list would
            // put them behind lines that come in where theirs were.
            let follows = self.list.is_following_tail();
            self.list.splice(0..self.list.item_count(), 0);
            self.list.splice(0..0, lines.len());
            if !follows {
                self.list.scroll_to(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                });
            }
            self.shown = now;
            return;
        }
        self.sync(lines);
    }

    fn on_key(&self, event: &KeyDownEvent) -> bool {
        if event.keystroke.modifiers.modified() {
            return false;
        }
        let page = self.list.viewport_bounds().size.height;
        match event.keystroke.key.as_str() {
            "up" => self.list.scroll_by(-size::CONSOLE_STEP),
            "down" => self.list.scroll_by(size::CONSOLE_STEP),
            "pageup" => self.list.scroll_by(-page),
            "pagedown" => self.list.scroll_by(page),
            "home" => self.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }),
            "end" => self.follow(),
            _ => return false,
        }
        true
    }

    /// The lines of the server `id`, which the keyboard can scroll.
    pub(super) fn view(
        &self,
        model: Entity<AppModel>,
        id: String,
        window: &mut Window,
        cx: &mut Context<OverviewPage>,
    ) -> impl IntoElement + use<> {
        let focus = self.focus.clone().tab_index(0).tab_stop(true);
        let rows = list(self.list.clone(), move |ix, _, cx| {
            let line = model
                .read(cx)
                .servers()
                .iter()
                .find(|item| item.id == id)
                .and_then(|item| item.view())
                .and_then(|view| view.console.get(ix));
            line.map_or_else(|| div().into_any_element(), row)
        });
        let room = size::CONSOLE_FOCUS_ROOM;
        div()
            .id("console")
            .test_support()
            .role(Role::Log)
            .aria_label("콘솔")
            .track_focus(&focus)
            .relative()
            .flex_1()
            .min_h_0()
            .m(room)
            .pl(size::CONSOLE_PAD_X - room)
            .pr(size::CONSOLE_PAD_BUTTON - room)
            .py(size::CONSOLE_PAD_Y - room)
            .text(text::CONSOLE)
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, _, cx| {
                if page.log.on_key(event) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .map(|this| match self.shown {
                Some(_) => this.child(rows.size_full()),
                None => this.child(
                    div()
                        .text(text::BODY)
                        .text_color(color::DIM)
                        .child(shell::line("console-empty", "아직 기록이 없습니다")),
                ),
            })
            .children(focus_mark(&self.focus, radius::CONTROL, window))
    }
}

/// One line: its time, and beside it what it says, which goes on below itself
/// where it is long.
fn row(line: &ConsoleLine) -> AnyElement {
    let time = clock(line.time);
    let message = match line.level {
        Level::Input => format!("> {}", plain(&line.text)),
        _ => plain(message_of(&line.text)),
    };
    let full = format!("{time}  {message}");
    // The color alone does not tell the level.
    let spoken = match line.level {
        Level::Warn => format!("경고, {full}"),
        Level::Error => format!("오류, {full}"),
        Level::Info | Level::Input => full.clone(),
    };
    div()
        .id(("console-line", line.seq as usize))
        .test_support()
        .role(Role::Label)
        .aria_label(spoken)
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .gap(size::CONSOLE_TIME_GAP)
        .when(line.level == Level::Warn, |this| {
            this.text_color(color::WAIT)
        })
        .when(line.level == Level::Error, |this| {
            this.text_color(color::FAIL)
        })
        .child(div().flex_none().text_color(color::FAINT).child(time))
        .child(
            div()
                .id("console-text")
                .test_support()
                .flex_1()
                .min_w_0()
                .child(message),
        )
        .into_any_element()
}

/// The time of day where the PC is, as "20:03:15".
fn clock(at: SystemTime) -> String {
    // Windows counts tenths of microseconds from 1601 on.
    const FROM_1601: u64 = 11_644_473_600 * 10_000_000;
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let ticks = FROM_1601 + (since.as_nanos() / 100) as u64;
    let ticks = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut universal = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: each call reads and writes only what it is given. Without a time
    // zone the one of the PC is meant.
    let told = unsafe {
        FileTimeToSystemTime(&ticks, &mut universal) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) != 0
    };
    let shown = if told { local } else { universal };
    format!(
        "{:02}:{:02}:{:02}",
        shown.wHour, shown.wMinute, shown.wSecond
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_time_of_day_is_told_to_the_second() {
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let seconds = |time: String| {
            let parts: Vec<u32> = time.split(':').map(|part| part.parse().unwrap()).collect();
            assert!(time.len() == 8 && parts.len() == 3, "{time}");
            parts[0] * 3600 + parts[1] * 60 + parts[2]
        };
        let (one, two) = (
            seconds(clock(at)),
            seconds(clock(at + Duration::from_secs(61))),
        );
        assert_eq!((two + 86_400 - one) % 86_400, 61);
    }
}
