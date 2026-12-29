//! The button of the header that copies where friends join the chosen server,
//! and what is said of an address that was copied.

use std::net::{IpAddr, SocketAddr};

use gpui_kit::{App, ClipboardItem, Entity, IntoElement, RenderOnce, SharedString, Window};
use mcsm_ui::{BtnStyle, IconName, ToastId, button, close_toast, toast};

use crate::{app::AppModel, messages::explain_no_address};

const HOME: &str = "같은 네트워크 주소를 복사했습니다";
const OUTSIDE: &str = "밖에서 접속하는 주소를 복사했습니다";

/// What is said of a copied address: whether it serves the home network alone
/// or leads in from outside. A name and an address of the internet do the
/// latter.
pub(crate) fn copied_words(address: &str) -> &'static str {
    let ip = address
        .parse::<SocketAddr>()
        .map(|at| at.ip())
        .or_else(|_| address.parse::<IpAddr>());
    let at_home = match ip {
        Ok(IpAddr::V4(ip)) => {
            let [first, second, ..] = ip.octets();
            // 100.64.0.0/10 is what a VPN between friends gives.
            let shared = first == 100 && (64..128).contains(&second);
            ip.is_private() || ip.is_link_local() || ip.is_loopback() || shared
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback()
        }
        Err(_) => false,
    };
    if at_home { HOME } else { OUTSIDE }
}

#[derive(IntoElement)]
pub(crate) struct CopyAddress {
    pub(crate) model: Entity<AppModel>,
    /// The chosen server: what was copied of one is not said of another.
    pub(crate) server: SharedString,
}

impl RenderOnce for CopyAddress {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The notice of the last copy, and of which server.
        let said = window.use_keyed_state("copied-address", cx, |_, _| {
            None::<(SharedString, ToastId)>
        });
        let of_another = said
            .read(cx)
            .as_ref()
            .is_some_and(|(of, _)| *of != self.server);
        if of_another && let Some((_, notice)) = said.update(cx, |said, _| said.take()) {
            window.defer(cx, move |window, cx| close_toast(notice, window, cx));
        }
        let (model, server) = (self.model.clone(), self.server.clone());
        let reason = match self.model.read(cx).address_of(&self.server) {
            Some(Err(why)) => Some(explain_no_address(*why)),
            None => Some("주소를 알아보는 중입니다"),
            Some(Ok(_)) => None,
        };
        let copy = button("copy-address", "주소 복사", BtnStyle::Secondary)
            .icon(IconName::Copy)
            .disabled(reason.is_some())
            .on_click(move |_, window, cx| {
                // As it is known now, not as it was when the button was drawn, and
                // only of the server it was drawn for.
                let Some(Ok(address)) = model.read(cx).address_of(&server).cloned() else {
                    return;
                };
                let words = copied_words(&address);
                cx.write_to_clipboard(ClipboardItem::new_string(address));
                let notice = toast(words).show_numbered(window, cx);
                said.update(cx, |said, _| {
                    *said = notice.map(|notice| (server.clone(), notice));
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

    use gpui_kit::{
        AppContext as _, Context, Render, TestAppContext, VisualTestContext, base::Root,
        test::TestWindowExt as _,
    };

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
        // With the root that draws the notice.
        let window = cx.add_window(|window, cx| {
            let header = cx.new(|_| Header { model, server });
            Root::new(header, window, cx)
        });
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click("copy-address", cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    #[test]
    fn an_address_is_said_to_be_of_the_network_or_to_lead_in_from_outside() {
        for at_home in [
            "192.168.0.12:25565",
            "10.0.0.2",
            "172.20.1.4:25570",
            "100.101.102.103:25565",
            "[fd12:3456::1]:25565",
        ] {
            assert_eq!(copied_words(at_home), HOME, "{at_home}");
        }
        for outside in [
            "203.0.113.7",
            "93.184.216.34:25570",
            "mc.example.com",
            "mc.example.com:25566",
            "[2001:db8::7]:25565",
        ] {
            assert_eq!(copied_words(outside), OUTSIDE, "{outside}");
        }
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
