//! The button of the header that copies where friends join the chosen server.

use std::time::Duration;

use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, IntoElement, RenderOnce, SharedString, Task, Window,
};
use mcsm_ui::{BtnStyle, IconName, button};

use crate::{app::AppModel, messages::explain_no_address};

/// How long the button says that the address was copied.
const SAID: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Copied {
    /// Takes the word back; `Some` while it is said.
    until: Option<Task<()>>,
}

#[derive(IntoElement)]
pub(crate) struct CopyAddress {
    pub(crate) model: Entity<AppModel>,
    /// The chosen server: what was copied of one is not said of another.
    pub(crate) server: SharedString,
}

impl RenderOnce for CopyAddress {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = (ElementId::from(self.server), "copied-address");
        let copied = window.use_keyed_state(key, cx, |_, _| Copied::default());
        let said = copied.read(cx).until.is_some();
        let model = self.model.clone();
        let reason = match self.model.read(cx).address() {
            Some(Err(why)) => Some(explain_no_address(*why)),
            None => Some("주소를 알아보는 중입니다"),
            Some(Ok(_)) => None,
        };
        let label = if said {
            "복사했습니다"
        } else {
            "주소 복사"
        };
        let copy = button("copy-address", label, BtnStyle::Secondary)
            .icon(IconName::Copy)
            .disabled(reason.is_some())
            .on_click(move |_, _, cx| {
                // As it is known now, not as it was when the button was drawn.
                let Some(Ok(address)) = model.read(cx).address().cloned() else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(address));
                copied.update(cx, |copied, cx| {
                    copied.until = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(SAID).await;
                        let _ = this.update(cx, |copied, cx| {
                            copied.until = None;
                            cx.notify();
                        });
                    }));
                    cx.notify();
                });
            });
        match reason {
            Some(reason) => copy.reason(reason),
            None => copy,
        }
    }
}
