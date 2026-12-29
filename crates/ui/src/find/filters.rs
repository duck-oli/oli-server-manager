//! The categories of a search, each taken in or left out.

use std::collections::HashMap;

use crate::{
    IconName, focus_mark_within, icon, keyed_focus, line, tip,
    tokens::{StyledText as _, color, radius, size, text as style},
};
use gpui_kit::{
    Context, Div, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Toggled, Window, base::Button, div,
    prelude::FluentBuilder as _,
};

/// The categories of a search, each taken in or left out. It tells [`Narrowed`].
pub struct Filters {
    /// What the part is called, and the id of that line.
    heading: (&'static str, &'static str),
    /// Each by Modrinth's name and as it is called.
    tags: &'static [(&'static str, &'static str)],
    /// `true` for one that a result has to have, `false` for one it must not.
    marks: HashMap<&'static str, bool>,
    /// It stands first in what narrows the search.
    first: bool,
}

pub struct Narrowed;

impl EventEmitter<Narrowed> for Filters {}

impl Filters {
    pub fn new(tags: &'static [(&'static str, &'static str)]) -> Self {
        Filters::titled("found-categories", "분류", tags)
    }

    /// For another part than the categories that is narrowed the same way.
    pub fn titled(
        id: &'static str,
        title: &'static str,
        tags: &'static [(&'static str, &'static str)],
    ) -> Self {
        Filters {
            heading: (id, title),
            tags,
            marks: HashMap::new(),
            first: false,
        }
    }

    /// For the part that stands first: no room is above its heading.
    pub fn first(mut self) -> Self {
        self.first = true;
        self
    }

    /// The categories a result has all of.
    pub fn with(&self) -> Vec<String> {
        self.marked(true)
    }

    /// The categories a result has none of.
    pub fn without(&self) -> Vec<String> {
        self.marked(false)
    }

    fn marked(&self, taken: bool) -> Vec<String> {
        let tags = self.tags.iter();
        tags.filter(|(tag, _)| self.marks.get(tag) == Some(&taken))
            .map(|(tag, _)| tag.to_string())
            .collect()
    }

    /// Takes a category in, or leaves it out; once more takes that back.
    fn mark(&mut self, tag: &'static str, taken: bool, cx: &mut Context<Self>) {
        match self.marks.get(tag) {
            Some(has) if *has == taken => self.marks.remove(tag),
            _ => self.marks.insert(tag, taken),
        };
        cx.emit(Narrowed);
        cx.notify();
    }

    /// One of the two buttons of a category.
    fn half(
        &self,
        tag: &'static str,
        taken: bool,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = SharedString::from(format!("tag-{tag}-{taken}"));
        let on = self.marks.get(tag) == Some(&taken);
        let focus = keyed_focus(&id.clone().into(), window, cx);
        let filters = cx.entity().downgrade();
        Button::new(id)
            .track_focus(&focus)
            .accessibility_label(name)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .relative()
            .flex()
            .items_center()
            .h(size::CONTROL_SMALL)
            // The piece cuts what it holds square: each half has the round
            // corners of its side itself.
            .map(|this| match taken {
                true => this.rounded_l(radius::CHIP),
                false => this.rounded_r(radius::CHIP),
            })
            .cursor_pointer()
            .when(on, |this| this.bg(color::RAISED).text_color(color::TEXT))
            .hover(|style| style.text_color(color::TEXT))
            // Within the half: the other one lies against it.
            .children(focus_mark_within(&focus, radius::CHIP, window))
            .on_click(move |_, _, cx| {
                let _ = filters.update(cx, |filters, cx| filters.mark(tag, taken, cx));
            })
    }
}

impl Render for Filters {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pairs: Vec<_> = self
            .tags
            .iter()
            .map(|&(tag, label)| {
                let left_out = self.marks.get(tag) == Some(&false);
                let take = self
                    .half(tag, true, label.to_string(), window, cx)
                    .px(size::FOUND_TAG_PAD)
                    .when(left_out, |this| this.line_through())
                    .child(label);
                let without = SharedString::from(format!("{label} 빼고 보기"));
                let leave = self
                    .half(tag, false, without.to_string(), window, cx)
                    .tooltip(move |window, cx| tip(without.clone(), window, cx))
                    .px(size::FOUND_TAG_PAD_NO)
                    .child(icon(IconName::Ban, size::FOUND_TAG_ICON, color::DIM));
                div()
                    .flex()
                    .flex_none()
                    .overflow_hidden()
                    .rounded(radius::CHIP)
                    .bg(color::MAIN)
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(take)
                    .child(leave)
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .child(
                heading(self.heading.0, self.heading.1)
                    .when(!self.first, |this| this.mt(size::FOUND_HEADING_ABOVE)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(size::FOUND_TAG_GAP)
                    .children(pairs),
            )
    }
}

/// The name of a part of what narrows a search.
fn heading(id: &'static str, name: &'static str) -> Div {
    div()
        .mb(size::CONTROL_GAP)
        .text(style::HEADING)
        .child(line(id, name))
}
