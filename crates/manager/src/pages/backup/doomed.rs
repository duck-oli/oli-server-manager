//! What a question about a limit of the backups shows of what goes with it:
//! [지울 백업 보기], and behind it when each was made, by server where the
//! limit is that of all of them. The questions of the page of backups and of
//! the app's settings both have it.

use std::{rc::Rc, time::SystemTime};

use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, prelude::FluentBuilder as _,
};
use mcsm_core::backup::Doomed;
use mcsm_ui::{
    BtnStyle, IconName, button, keyboard_scroll, reveal,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use super::text::{format_backup_time_among, shared_minutes};
use crate::shell::line;

/// The answer that lowers a limit, in both questions.
pub(crate) const SHRINK: &str = "지우고 줄이기";
const SEE: &str = "지울 백업 보기";
/// Why the question is there again.
const CHANGED: &str = "그사이 지울 백업이 바뀌었습니다.";

/// Those of one server.
struct Group {
    /// `None` where the question is about one server only.
    server: Option<SharedString>,
    made: Vec<SharedString>,
}

pub(crate) struct DoomedView {
    groups: Rc<Vec<Group>>,
    /// Stays so when the question is asked again.
    open: bool,
    changed: bool,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

impl DoomedView {
    pub(crate) fn new(cx: &mut Context<Self>) -> DoomedView {
        DoomedView {
            groups: Rc::default(),
            open: false,
            changed: false,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    /// Takes what goes. `servers` are the ids and names of the listed servers,
    /// in their order, for a limit of all of them, else `None`. `changed`: the
    /// question was answered for something else.
    pub(crate) fn show(
        &mut self,
        doomed: &[Doomed],
        servers: Option<&[(String, String)]>,
        changed: bool,
        cx: &mut Context<Self>,
    ) {
        let now = SystemTime::now();
        let said = |of: Vec<SystemTime>| -> Vec<SharedString> {
            let shared = shared_minutes(of.iter().copied(), now);
            let said = of.iter();
            said.map(|at| format_backup_time_among(*at, now, &shared).into())
                .collect()
        };
        let made_of = |server: Option<&str>| {
            let of = doomed
                .iter()
                .filter(|one| server.is_none_or(|id| one.server == id));
            let mut made: Vec<SystemTime> = of.map(|one| one.at).collect();
            made.sort();
            made
        };
        self.groups = Rc::new(match servers {
            None => vec![Group {
                server: None,
                made: said(made_of(None)),
            }],
            Some(servers) => servers
                .iter()
                .map(|(id, name)| (name, made_of(Some(id))))
                .filter(|(_, made)| !made.is_empty())
                .map(|(name, made)| Group {
                    server: Some(name.clone().into()),
                    made: said(made),
                })
                .collect(),
        });
        self.changed = changed;
        cx.notify();
    }
}

/// When each of them was made, in a list that scrolls.
fn list(
    groups: &[Group],
    scroll: &ScrollHandle,
    focus: &FocusHandle,
    window: &mut Window,
) -> impl IntoElement + use<> {
    let mut rows: Vec<AnyElement> = Vec::new();
    for group in groups {
        if let Some(server) = &group.server {
            rows.push(
                div()
                    .flex_none()
                    .pt(size::PACK_PAD_Y)
                    .text(text::LABEL)
                    .child(line(("doomed-server", rows.len()), server.clone()))
                    .into_any_element(),
            );
        }
        for at in &group.made {
            rows.push(
                div()
                    .flex_none()
                    .text_color(color::DIM)
                    .tabular()
                    .child(line(("doomed-at", rows.len()), at.clone()))
                    .into_any_element(),
            );
        }
    }
    let list = div()
        .id("doomed-list")
        .test_support()
        .max_h(size::BACKUP_DOOMED_LIST)
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .children(rows);
    // The bar stands in the margin of the window: the lines end where the
    // buttons below them do.
    let list = keyboard_scroll(
        list.pr(size::BAR_ROOM),
        "지울 백업 목록",
        radius::CONTROL,
        scroll,
        focus,
        window,
    );
    with_scrollbar(list, "doomed-bar", scroll, Pixels::ZERO).mr(-size::BAR_ROOM)
}

impl Render for DoomedView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let see = button("doomed-see", SEE, BtnStyle::Secondary)
            .icon(match self.open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            })
            .compact()
            .expanded(self.open)
            .on_click(cx.listener(|view, _, _, cx| {
                view.open = !view.open;
                cx.notify();
            }));
        let kept = (self.groups.clone(), self.scroll.clone(), self.focus.clone());
        let part = reveal(
            "doomed-part",
            self.open.then_some(kept),
            |(groups, scroll, focus), window, _| list(&groups, &scroll, &focus, window),
        );
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .when(self.changed, |this| {
                this.child(
                    div()
                        .text_color(color::WAIT)
                        .child(line("doomed-changed", CHANGED)),
                )
            })
            .child(div().flex().child(see))
            .child(part.gap(size::DIALOG_GAP))
    }
}
