//! Changing the version of something that is there: the window that lists the
//! versions that fit the server.

use std::time::SystemTime;

use gpui_kit::{
    AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Pixels, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Toggled, Window,
    base::Button, div, prelude::FluentBuilder as _,
};
use mcsm_core::content::{
    From, ItemId,
    modrinth::{Channel, Version},
};
use mcsm_ui::{
    BtnStyle, dialog, focus_mark_within,
    tokens::{StyledText as _, color, radius, size, text as style},
    with_scrollbar,
};

use super::{ContentPage, text};
use crate::shell::line;

/// The versions, of which one is chosen.
pub(super) struct VersionList {
    versions: Vec<Version>,
    /// What each is called: its number, unless [`VersionList::named`] said else.
    names: Vec<String>,
    /// The id of the one that is there.
    current: String,
    /// The one that is marked, if any is.
    chosen: Option<usize>,
    focus: Vec<FocusHandle>,
    scroll: ScrollHandle,
}

impl VersionList {
    pub(super) fn new(versions: Vec<Version>, current: String, cx: &mut Context<Self>) -> Self {
        let chosen = versions.iter().position(|version| version.id == current);
        let focus = versions.iter().map(|_| cx.focus_handle()).collect();
        let scroll = ScrollHandle::new();
        // An old one can be far down the list.
        if let Some(ix) = chosen {
            scroll.scroll_to_item(ix);
        }
        VersionList {
            names: versions
                .iter()
                .map(|version| version.number.clone())
                .collect(),
            versions,
            current,
            chosen,
            focus,
            scroll,
        }
    }

    /// Calls the versions otherwise than by their numbers alone.
    pub(super) fn named(mut self, names: Vec<String>) -> Self {
        self.names = names;
        self
    }

    /// The marked one, if it is another than the one that is there.
    pub(super) fn other(&self) -> Option<&Version> {
        let chosen = self.versions.get(self.chosen?)?;
        (chosen.id != self.current).then_some(chosen)
    }

    fn choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen = Some(ix);
        self.scroll.scroll_to_item(ix);
        if let Some(focus) = self.focus.get(ix) {
            focus.focus(window, cx);
        }
        // The button that changes it goes by what is marked.
        window.refresh();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.versions.len().checked_sub(1) else {
            return;
        };
        if event.keystroke.modifiers.modified() {
            return;
        }
        let at = self.chosen.unwrap_or(0);
        let to = match event.keystroke.key.as_str() {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(last),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        self.choose(to, window, cx);
        cx.stop_propagation();
    }
}

impl Render for VersionList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.versions.is_empty() {
            return div()
                .text_color(color::DIM)
                .child(line("version-none", "이 서버에 맞는 버전이 없습니다"))
                .into_any_element();
        }
        let now = SystemTime::now();
        // The keyboard comes to one of them.
        let stop = self.chosen.unwrap_or(0);
        let rows: Vec<_> = self
            .versions
            .iter()
            .enumerate()
            .map(|(ix, version)| {
                let chosen = self.chosen == Some(ix);
                let early = match version.channel {
                    Channel::Release => None,
                    Channel::Beta => Some("베타"),
                    Channel::Alpha => Some("알파"),
                };
                let said = match version.id == self.current {
                    true => "지금 버전".to_string(),
                    false => text::on_day(version.published, now),
                };
                let number = self.names[ix].clone();
                let name = match early {
                    Some(early) => format!("{number} {early}"),
                    None => number.clone(),
                };
                let focus = self.focus[ix].clone();
                let list = cx.entity().downgrade();
                Button::new(("version", ix))
                    .track_focus(&focus)
                    .tab_stop(ix == stop)
                    .role(Role::RadioButton)
                    .accessibility_label(SharedString::from(name))
                    .aria_description(SharedString::from(said.clone()))
                    .aria_toggled(if chosen {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(size::CONTROL_GAP)
                    .h(size::VERSION_ROW)
                    .w_full()
                    .px(size::FIELD_PAD)
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .when(chosen, |this| this.bg(color::RAISED))
                    .when(!chosen, |this| this.hover(|style| style.bg(color::RAIL)))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(size::CONTROL_GAP)
                            .min_w_0()
                            .child(div().truncate().child(number))
                            .children(early.map(|early| {
                                div()
                                    .text(style::CAPTION)
                                    .text_color(color::DIM)
                                    .child(early)
                            })),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .child(said),
                    )
                    // Within the line: the list cuts off what is around it.
                    .children(focus_mark_within(&focus, radius::CONTROL, window))
                    .on_click(move |_, window, cx| {
                        let _ = list.update(cx, |list, cx| list.choose(ix, window, cx));
                    })
            })
            .collect();
        let list = div()
            .id("versions")
            .test_support()
            .role(Role::RadioGroup)
            .aria_label("버전")
            .flex()
            .flex_col()
            .gap(size::VERSION_GAP)
            .max_h(size::VERSIONS_SEEN)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .pr(size::BAR_ROOM)
            .on_key_down(cx.listener(Self::on_key))
            .children(rows);
        // The bar stands in the margin of the window: the lines end where the
        // buttons below them do.
        with_scrollbar(list, "versions-bar", &self.scroll, Pixels::ZERO)
            .mr(-size::BAR_ROOM)
            .into_any_element()
    }
}

impl ContentPage {
    /// Asks what versions there are of the one at `at`, and lists them.
    pub(super) fn choose_version(
        &mut self,
        at: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(server), Some(kind), Some(item)) =
            (self.server.clone(), self.kind(cx), self.item(&at, cx))
        else {
            return;
        };
        let From::Modrinth {
            project, version, ..
        } = &item.from
        else {
            return;
        };
        if self.busy.contains_key(&server) {
            return;
        }
        let (name, project, current) = (item.name.clone(), project.clone(), version.clone());
        self.busy.insert(server.clone(), Vec::new());
        let listed = self
            .model
            .read(cx)
            .backend()
            .content_versions(&server, at.clone());
        cx.spawn_in(window, async move |page, cx| {
            let listed = listed.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.busy.remove(&server);
                cx.notify();
                // Only over the list that it was asked from.
                if page.server.as_ref() != Some(&server)
                    || !page.shown
                    || page.kind(cx) != Some(kind)
                    || page.finding.is_some()
                {
                    return;
                }
                let versions = match listed {
                    Ok(versions) => versions,
                    Err(error) => {
                        page.fail(&server, "버전을 볼 수 없습니다", &error, cx);
                        return;
                    }
                };
                // Nor for one that is gone, or waits for something by now.
                if page.item(&at, cx).is_none_or(|item| item.waiting.is_some()) {
                    return;
                }
                let list = cx.new(|cx| VersionList::new(versions, current, cx));
                let (shown, asked) = (list.clone(), list.clone());
                let page = cx.entity().downgrade();
                dialog(format!("{name} 버전"))
                    .body(move |_, _| shown.clone())
                    .live_action(
                        move |cx| ("바꾸기".into(), asked.read(cx).other().is_some()),
                        BtnStyle::Primary,
                        move |window, cx| {
                            let Some(to) = list.read(cx).other().map(|to| to.id.clone()) else {
                                return false;
                            };
                            let _ = page.update(cx, |page, cx| {
                                // Not for another server than the one asked about.
                                if page.server.as_ref() == Some(&server) {
                                    let (project, name) = (project.clone(), name.clone());
                                    let of = Some((at.clone(), to));
                                    page.put_in(kind, project, of, name, window, cx);
                                }
                            });
                            true
                        },
                    )
                    .open(window, cx);
            });
        })
        .detach();
        cx.notify();
    }
}
