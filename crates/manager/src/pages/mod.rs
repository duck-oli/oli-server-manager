//! One file per page. The shell draws the title and the server's buttons; the
//! page draws what is below.

use gpui_kit::{AnyElement, App, AppContext as _, Entity, IntoElement, Window};
use mcsm_core::model::JavaVendor;

use crate::app::{AppModel, Page};

/// What is done once a page has asked about its text that is not saved:
/// `true` if nothing is lost by leaving it now.
pub type Left = Box<dyn FnOnce(bool, &mut Window, &mut App)>;

pub mod add_server;
pub mod app_settings;
pub mod files;
pub mod memory;
pub mod overview;
pub mod performance;
pub mod settings;

fn vendor_name(vendor: JavaVendor) -> &'static str {
    match vendor {
        JavaVendor::Mojang => "Mojang",
        JavaVendor::Adoptium => "Adoptium",
    }
}

/// The particle after a number, as it is read: "25가", "17이".
fn subject(number: u32) -> &'static str {
    match number % 10 {
        2 | 4 | 5 | 9 => "가",
        _ => "이",
    }
}

/// The pages of one window.
pub struct Pages {
    overview: Entity<overview::OverviewPage>,
    performance: Entity<performance::PerformancePage>,
    files: Entity<files::FilesPage>,
    settings: Entity<settings::SettingsPage>,
    add_server: Entity<add_server::AddServerPage>,
    app_settings: Entity<app_settings::AppSettingsPage>,
}

impl Pages {
    pub fn new(model: &Entity<AppModel>, window: &mut Window, cx: &mut App) -> Pages {
        Pages {
            overview: cx.new(|cx| overview::OverviewPage::new(model.clone(), window, cx)),
            performance: cx.new(|cx| performance::PerformancePage::new(model.clone(), window, cx)),
            files: cx.new(|cx| files::FilesPage::new(model.clone(), window, cx)),
            settings: cx.new(|cx| settings::SettingsPage::new(model.clone(), window, cx)),
            add_server: cx.new(|cx| add_server::AddServerPage::new(model.clone(), window, cx)),
            app_settings: cx
                .new(|cx| app_settings::AppSettingsPage::new(model.clone(), window, cx)),
        }
    }

    pub fn title(page: Page) -> &'static str {
        match page {
            Page::Overview => overview::TITLE,
            Page::Performance => performance::TITLE,
            Page::Files => files::TITLE,
            Page::Settings => settings::TITLE,
            Page::AddServer => add_server::TITLE,
            Page::AppSettings => app_settings::TITLE,
        }
    }

    /// Asks a page that holds text that is not saved what is to become of it.
    pub fn ask_to_leave(&self, page: Page, left: Left, window: &mut Window, cx: &mut App) {
        match page {
            Page::Files => self.files.update(cx, |page, cx| {
                page.ask_to_leave(left, window, cx);
            }),
            Page::Settings => self.settings.update(cx, |page, cx| {
                page.ask_to_leave(left, window, cx);
            }),
            // No other page holds any.
            _ => left(true, window, cx),
        }
    }

    pub fn view(&self, page: Page) -> AnyElement {
        match page {
            Page::Overview => self.overview.clone().into_any_element(),
            Page::Performance => self.performance.clone().into_any_element(),
            Page::Files => self.files.clone().into_any_element(),
            Page::Settings => self.settings.clone().into_any_element(),
            Page::AddServer => self.add_server.clone().into_any_element(),
            Page::AppSettings => self.app_settings.clone().into_any_element(),
        }
    }
}
