//! The controls of the entries, with what each keeps from frame to frame.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, IntoElement,
    ParentElement as _, SharedString, Styled as _, Subscription, Window,
    component::input::InputEvent, div, prelude::FluentBuilder as _,
};
use mcsm_core::config::{Format, schema};
use mcsm_ui::{
    BtnStyle, IconName, InputState, SliderState, Surface, button,
    controls::SliderEvent,
    icon_button, select, slider, switch, text_input,
    tokens::{StyledText as _, color, size, text},
};

use super::{
    SettingsPage,
    file::{DISTANCE, Row, Widget, on, shown},
    list::{part, row_id},
};
use crate::shell::line;

const FIXED: &str = "서버가 쓰는 값이라 바꿀 수 없습니다";

pub(super) struct Typed {
    pub(super) input: Entity<InputState>,
    /// What the field was last given or gave. It is only set when the page
    /// says something else.
    pub(super) last: String,
    _heard: Subscription,
}

pub(super) struct Slide {
    pub(super) state: Entity<SliderState>,
    pub(super) last: u32,
    _heard: Subscription,
}

/// What the controls of one entry keep from frame to frame.
pub(super) struct Control {
    /// Of the whole line, to know the line the focus is in.
    pub(super) row: FocusHandle,
    /// Of the switch, choice, slider or button.
    pub(super) main: FocusHandle,
    pub(super) eye: FocusHandle,
    pub(super) typed: Option<Typed>,
    pub(super) slide: Option<Slide>,
    pub(super) revealed: bool,
}

impl SettingsPage {
    /// The control of one entry, with `typed` in it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn control_of(
        &mut self,
        path: &str,
        row: &Row,
        format: Format,
        typed: &str,
        wrong: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = row_id(path, &row.key);
        let control_id = part(&id, "control");
        let name: SharedString = row.name.clone().into();
        let at = (path.to_string(), row.key.clone());
        let main = self.list.control(path, &row.key, cx).main.clone();
        let page = cx.entity().downgrade();
        let put = move |typed: String, cx: &mut App| {
            let _ = page.update(cx, |page, cx| page.typed(&at.0, &at.1, typed, cx));
        };
        match row.widget {
            Widget::Switch => div()
                .flex()
                .justify_end()
                .child(
                    switch(control_id, name, on(typed))
                        .track_focus(&main)
                        .on_change(move |on, _, cx| put(on.to_string(), cx)),
                )
                .into_any_element(),
            Widget::Choice(field) => {
                let schema::FieldKind::Choice(choices) = field.kind else {
                    return div().into_any_element();
                };
                let was = shown(&row.value);
                // Which words it goes by for a type of world.
                let game = self.config(cx).map(|config| config.game);
                let game = game.unwrap_or_default();
                // What the file has can be none of them. It stays to be
                // chosen again, as it is written.
                let mut own: Vec<String> = Vec::new();
                for value in [was.as_str(), typed] {
                    let known = schema::choice_label(field, value).is_some();
                    if !known && !own.iter().any(|other| other == value) {
                        own.push(value.to_string());
                    }
                }
                let labels: Vec<SharedString> = choices
                    .iter()
                    .map(|(_, label)| SharedString::from(*label))
                    .chain(own.iter().map(|value| value.clone().into()))
                    .collect();
                let selected = match schema::choice_label(field, typed) {
                    Some(label) => labels.iter().position(|other| other.as_ref() == label),
                    None => own
                        .iter()
                        .position(|value| value == typed)
                        .map(|at| choices.len() + at),
                };
                select(control_id, name, &labels, selected, Surface::Card)
                    .track_focus(&main)
                    .on_select(move |ix, _, cx| {
                        let picked = match choices.get(ix) {
                            Some((value, _)) => schema::choice_to_stored(field, value, &was, &game),
                            None => match own.get(ix - choices.len()) {
                                Some(value) => value.clone(),
                                None => return,
                            },
                        };
                        put(picked, cx);
                    })
                    .into_any_element()
            }
            Widget::Distance => {
                let chunks = typed.parse().unwrap_or(DISTANCE.0);
                let state = self.slide(path, &row.key, chunks, window, cx);
                div()
                    .flex()
                    .items_center()
                    .gap(size::FORM_GAP)
                    .child(
                        div()
                            .flex_1()
                            .child(slider(&state, name).track_focus(&main)),
                    )
                    .child(
                        div()
                            .w(size::SLIDER_VALUE)
                            .flex_none()
                            .flex()
                            .justify_end()
                            .tabular()
                            .child(line(part(&id, "chunks"), format!("{chunks}청크"))),
                    )
                    .into_any_element()
            }
            Widget::Number | Widget::Text => {
                let input = self.input(path, &row.key, typed, false, window, cx);
                let field = text_input(&input, name, Surface::Card);
                let field = if row.widget == Widget::Number {
                    field.short_at_end(size::SETTINGS_NUMBER)
                } else if format != Format::Properties {
                    field.mono()
                } else {
                    field
                };
                match wrong {
                    Some(wrong) => field.invalid(wrong),
                    None => field,
                }
                .into_any_element()
            }
            Widget::Secret => {
                let input = self.input(path, &row.key, typed, true, window, cx);
                let control = self.list.control(path, &row.key, cx);
                let (revealed, eye) = (control.revealed, control.eye.clone());
                let field = text_input(&input, name.clone(), Surface::Card);
                let field = match wrong {
                    Some(wrong) => field.invalid(wrong),
                    None => field,
                };
                let (icon, verb) = if revealed {
                    (IconName::EyeOff, "가리기")
                } else {
                    (IconName::Eye, "보기")
                };
                let (path, key) = (path.to_string(), row.key.clone());
                div()
                    .flex()
                    .items_center()
                    .gap(size::FORM_GAP)
                    .child(div().flex_1().child(field))
                    .child(
                        icon_button(part(&id, "eye"), icon, &format!("{name} {verb}"))
                            .small()
                            .track_focus(&eye)
                            .on_click(cx.listener(move |page, _, window, cx| {
                                page.reveal(&path, &key, window, cx);
                            })),
                    )
                    .into_any_element()
            }
            Widget::Fixed => div()
                .flex()
                .flex_col()
                .items_end()
                .gap(size::FORM_GAP)
                .child(line(part(&id, "value"), typed.to_string()))
                .child(
                    div()
                        .text(text::CAPTION)
                        .text_color(color::DIM)
                        .child(line(part(&id, "fixed"), FIXED)),
                )
                .into_any_element(),
            Widget::Complex => {
                let path = path.to_string();
                let why = self.tab(&path).and_then(|tab| self.no_text(tab));
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(size::FORM_GAP)
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            .child(line(part(&id, "complex"), "원문 보기에서 고칠 수 있습니다")),
                    )
                    .child(
                        button(control_id, "원문 보기", BtnStyle::Secondary)
                            .small()
                            .name(format!("{name} 원문 보기"))
                            .disabled(why.is_some())
                            .when_some(why, |button, why| button.reason(why))
                            .track_focus(&main)
                            .on_click(cx.listener(move |page, _, window, cx| {
                                page.open_at(page.open_of(&path), window, cx);
                                page.open_raw(path.clone(), true, window, cx);
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    /// What the user typed or chose for an entry.
    fn typed(&mut self, path: &str, key: &[String], typed: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(path) {
            tab.typed(key, typed);
            // A text of the file that nobody typed in would not show this: the
            // form is what is looked at from now on.
            if tab.edits.contains_key(key) && self.raws.get(path).is_some_and(|raw| !raw.dirty(cx))
            {
                self.raws.remove(path);
            }
        }
        self.changed(cx);
    }

    fn reveal(&mut self, path: &str, key: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let control = self.list.control(path, key, cx);
        control.revealed = !control.revealed;
        let masked = !control.revealed;
        if let Some(typed) = &control.typed {
            typed
                .input
                .update(cx, |input, cx| input.set_masked(masked, window, cx));
        }
        cx.notify();
    }

    /// The field of an entry, holding `text`.
    pub(super) fn input(
        &mut self,
        path: &str,
        key: &[String],
        text: &str,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(typed) = &mut self.list.control(path, key, cx).typed {
            let input = typed.input.clone();
            if typed.last != text {
                typed.last = text.to_string();
                input.update(cx, |input, cx| {
                    input.set_value(text.to_string(), window, cx)
                });
            }
            return input;
        }
        let value = text.to_string();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(secret)
                .default_value(value)
        });
        let at = (path.to_string(), key.to_vec());
        let heard = cx.subscribe(&input, move |page, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                if let Some(typed) = &mut page.list.control(&at.0, &at.1, cx).typed {
                    typed.last = value.clone();
                }
                page.typed(&at.0, &at.1, value, cx);
            }
        });
        self.list.control(path, key, cx).typed = Some(Typed {
            input: input.clone(),
            last: text.to_string(),
            _heard: heard,
        });
        input
    }

    /// The slider of a distance, at `chunks`.
    fn slide(
        &mut self,
        path: &str,
        key: &[String],
        chunks: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        if let Some(slide) = &mut self.list.control(path, key, cx).slide {
            let state = slide.state.clone();
            if slide.last != chunks {
                slide.last = chunks;
                state.update(cx, |state, cx| state.set_value(chunks as f32, window, cx));
            }
            return state;
        }
        let state = cx.new(|_| {
            SliderState::new()
                .min(DISTANCE.0 as f32)
                .max(DISTANCE.1 as f32)
                .step(1.)
                .default_value(chunks as f32)
        });
        let at = (path.to_string(), key.to_vec());
        let heard = cx.subscribe(&state, move |page, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            let chunks = value.end().round() as u32;
            if let Some(slide) = &mut page.list.control(&at.0, &at.1, cx).slide {
                slide.last = chunks;
            }
            page.typed(&at.0, &at.1, chunks.to_string(), cx);
        });
        self.list.control(path, key, cx).slide = Some(Slide {
            state: state.clone(),
            last: chunks,
            _heard: heard,
        });
        state
    }
}
