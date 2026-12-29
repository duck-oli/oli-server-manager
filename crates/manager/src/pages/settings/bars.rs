//! What is under a tab: the line about its file, and the save bar.

use gpui_kit::{
    Context, IntoElement, ParentElement as _, Rgba, Styled as _, div, prelude::FluentBuilder as _,
};
use mcsm_core::config::Format;
use mcsm_ui::{
    BtnStyle, button, reveal,
    tokens::{StyledText as _, color, size, text},
};

use super::SettingsPage;
use crate::shell::line;

const NOT_READY: &str = "서버를 처음 켜면 나머지 설정이 나옵니다";

impl SettingsPage {
    /// What is said below a tab, and the button that shows its file as text.
    pub(super) fn footer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.query(cx).is_empty() {
            return None;
        }
        let not_ready = self.config(cx).is_some_and(|config| !config.settings_ready);
        let tab = match self.open_path() {
            Some(path) => Some(self.tab(path)?),
            // The start is what is seen first while the file holds nothing
            // of the often used.
            None if not_ready && !self.has_common() => None,
            None => return None,
        };
        let (said, view) = match tab {
            Some(tab) => {
                let path = tab.file.path.clone();
                let said = if not_ready {
                    NOT_READY.to_string()
                } else {
                    path.clone()
                };
                let text = self.raws.contains_key(&path);
                let shown = tab.file.format != Format::Raw && tab.document.is_some() && !tab.gone;
                let why = (!text).then(|| self.no_text(tab)).flatten();
                let view = shown.then(|| {
                    let label = if text {
                        "목록으로 보기"
                    } else {
                        "원문 보기"
                    };
                    // One button for both ways, so that the focus stays on it.
                    button("view-toggle", label, BtnStyle::Secondary)
                        .small()
                        .disabled(why.is_some())
                        .when_some(why, |button, why| button.reason(why))
                        .on_click(cx.listener(move |page, _, window, cx| {
                            if text {
                                page.leave_raw(path.clone(), window, cx);
                            } else {
                                page.open_raw(path.clone(), false, window, cx);
                            }
                        }))
                });
                (said, view)
            }
            None => (NOT_READY.to_string(), None),
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(size::CONTROL_GAP)
                .mt(size::SETTINGS_NOTE_ABOVE)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text(text::CAPTION)
                        .text_color(color::DIM)
                        .child(line("settings-file", said)),
                )
                .children(view),
        )
    }

    /// The count of what is changed, or what became of the last save, and the
    /// buttons for all of it.
    pub(super) fn save_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self.count(cx);
        let lost = self.unsavable(cx);
        let savable = count.saturating_sub(lost);
        let saving = self.saving();
        let said = if saving {
            "저장하는 중".to_string()
        } else {
            let changed = (savable > 0)
                .then(|| format!("바꾼 항목 {savable}개, 저장한 뒤 다시 시작하면 적용됩니다"));
            let gone = (lost > 0).then(|| format!("저장할 수 없는 항목 {lost}개"));
            match (changed, gone) {
                (Some(changed), Some(gone)) => format!("{changed}. {gone}"),
                (Some(one), None) | (None, Some(one)) => one,
                (None, None) => self.said.unwrap_or("바꾼 항목이 없습니다").to_string(),
            }
        };
        // Only what is gone can be found again.
        let again = (!saving && self.lost(cx) > 0).then(|| {
            button("look-again", "다시 확인", BtnStyle::Secondary)
                .small()
                .on_click(cx.listener(|page, _, window, cx| page.look_again(window, cx)))
        });
        let unread = self
            .unread
            .as_ref()
            .filter(|(path, _)| self.open_path() == Some(path) && self.query(cx).is_empty());
        let failures: Vec<String> = self
            .failures
            .iter()
            .chain(unread.map(|(_, said)| said))
            .cloned()
            .collect();
        // Lines of one kind open and close together, above the buttons. Of each
        // server its own, so that none closes on another.
        let server = self.server.as_deref().unwrap_or_default();
        let lines = |id: &'static str, said: Vec<String>, colour: Rgba| {
            let said = (!said.is_empty()).then_some(said);
            reveal(format!("{id}-place-{server}"), said, move |said, _, _| {
                let lines = said.into_iter().enumerate().map(|(ix, said)| {
                    let shown = div().text(text::CAPTION).text_color(colour);
                    shown.child(line((id, ix), said))
                });
                div().flex().flex_col().gap(size::FORM_GAP).children(lines)
            })
            .gap(size::FORM_GAP)
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(size::FORM_GAP)
            .mt(size::FORM_BAR_ABOVE)
            .child(lines("settings-note", self.notes.clone(), color::WAIT))
            .child(lines("settings-failure", failures, color::FAIL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(size::CONTROL_GAP)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(size::CONTROL_GAP)
                            .child(
                                div()
                                    .min_w_0()
                                    .text_color(color::DIM)
                                    .child(line("settings-count", said)),
                            )
                            .children(again),
                    )
                    .child(
                        button("undo", "되돌리기", BtnStyle::Secondary)
                            .disabled(count == 0 || saving)
                            .on_click(cx.listener(|page, _, window, cx| page.undo(window, cx))),
                    )
                    .child(
                        button("save", "저장", BtnStyle::Primary)
                            .disabled(savable == 0 || saving || self.invalid(cx))
                            .on_click(
                                cx.listener(|page, _, window, cx| page.save(None, window, cx)),
                            ),
                    ),
            )
    }
}
