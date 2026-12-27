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
        let key = (ElementId::from(self.server.clone()), "copied-address");
        let copied = window.use_keyed_state(key, cx, |_, _| Copied::default());
        let said = copied.read(cx).until.is_some();
        let (model, server) = (self.model.clone(), self.server.clone());
        let reason = match self.model.read(cx).address_of(&self.server) {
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
                // As it is known now, not as it was when the button was drawn, and
                // only of the server it was drawn for.
                let Some(Ok(address)) = model.read(cx).address_of(&server).cloned() else {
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

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::{Context, Render, TestAppContext, VisualTestContext, test::TestWindowExt as _};

    use super::*;
    use crate::{
        app::{Desktop, Notification},
        demo::DemoBackend,
    };

    struct NoDesktop;

    impl Desktop for NoDesktop {
        fn quit(&self, _: &mut App) {}
        fn notify(&self, _: Notification) {}
        fn set_live(&self, _: usize) {}
        fn has_tray(&self) -> bool {
            true
        }
        fn minimize(&self, _: &mut Window) {}
    }

    /// A header that was drawn while `server` was chosen.
    struct Header {
        model: Entity<AppModel>,
        server: &'static str,
    }

    impl Render for Header {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            CopyAddress {
                model: self.model.clone(),
                server: self.server.into(),
            }
        }
    }

    fn copied(server: &'static str, cx: &mut TestAppContext) -> Option<String> {
        cx.update(mcsm_ui::init);
        let model = cx.update(|cx| {
            let backend = Rc::new(DemoBackend::mockup());
            AppModel::launch(backend, Rc::new(NoDesktop), cx)
        });
        cx.run_until_parked();
        // Another server is chosen, and its address is there.
        cx.update(|cx| model.update(cx, |model, cx| model.select("lab", cx)));
        cx.run_until_parked();
        let window = cx.add_window(|_, _| Header { model, server });
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click("copy-address", cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    #[gpui_kit::test]
    fn a_button_copies_the_address_of_its_server(cx: &mut TestAppContext) {
        assert_eq!(copied("lab", cx).as_deref(), Some("192.168.0.12:25565"));
    }

    #[gpui_kit::test]
    fn a_button_drawn_for_another_server_copies_nothing(cx: &mut TestAppContext) {
        assert_eq!(copied("oak", cx), None);
    }
}
