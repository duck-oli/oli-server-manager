//! The tab of a file that is not there any more. It stays for what was typed,
//! until the user takes that elsewhere or drops it.

use gpui_kit::{
    AnyElement, ClipboardItem, Context, IntoElement, ParentElement as _, Styled as _, div,
};
use mcsm_ui::{
    BtnStyle, button, card,
    tokens::{StyledText as _, color, size, text},
};

use super::SettingsPage;
use crate::shell::line;

impl SettingsPage {
    /// Says that the file is gone, with what can still be done.
    pub(super) fn gone_card(&self, path: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (copied, dropped) = (path.to_string(), path.to_string());
        card()
            .flex_none()
            .flex()
            .items_center()
            .gap(size::CONTROL_GAP)
            .px(size::FILE_PAD_X)
            .py(size::FILE_EMPTY_PAD)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_color(color::WAIT)
                            .child(line("file-gone", format!("{path} 파일이 없어졌습니다"))),
                    )
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            .child(line("file-gone-kept", "바꾼 내용은 여기에만 남아 있습니다")),
                    ),
            )
            .child(
                button("copy-gone", "내 내용 복사", BtnStyle::Secondary).on_click(cx.listener(
                    move |page, _, _, cx| {
                        let text = match page.raws.get(&copied) {
                            Some(raw) => Some(raw.editor.read(cx).value().to_string()),
                            None => page.tab(&copied).map(|tab| tab.typed_text()),
                        };
                        if let Some(text) = text {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    },
                )),
            )
            .child(
                button("drop-gone", "버리기", BtnStyle::Secondary).on_click(cx.listener(
                    move |page, _, _, cx| {
                        page.tabs.retain(|tab| tab.file.path != dropped);
                        page.raws.remove(&dropped);
                        page.open = None;
                        page.failures.clear();
                        page.changed(cx);
                    },
                )),
            )
    }

    /// The tab of a gone file of which only entries were changed: their values
    /// are not shown, only copied.
    pub(super) fn gone_view(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.gone_card(path, cx))
            .into_any_element()
    }
}
