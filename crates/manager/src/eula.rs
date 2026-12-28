//! The question that only the user can answer with yes: the Minecraft EULA.

use gpui_kit::{ParentElement as _, Styled as _, div};
use mcsm_ui::{
    Dialog, dialog, link,
    tokens::{color, size},
};

use crate::shell::line;

pub(crate) const TITLE: &str = "Minecraft EULA에 동의하시겠어요?";
const EULA_URL: &str = "https://aka.ms/MinecraftEULA";

/// The dialog about the EULA, still without the button that says yes: that is
/// added with [`Dialog::consent`], so that only a press of its own agrees.
pub(crate) fn eula_dialog() -> Dialog {
    dialog(TITLE).body(|_, _| {
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(size::DIALOG_GAP)
            .text_color(color::DIM)
            .child(line(
                "eula-text",
                "서버를 켜려면 Mojang의 이용 약관에 동의해야 합니다. 동의하면 이 서버의 \
                 eula.txt에 기록합니다.",
            ))
            .child(link("eula-link", "EULA 읽어 보기").on_click(|_, _, cx| cx.open_url(EULA_URL)))
    })
}
