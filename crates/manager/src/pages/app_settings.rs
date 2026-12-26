//! The settings of the app itself.
//! A stand-in until its own task fills it.

use gpui_kit::{Context, Entity, IntoElement, Render, Window};

use crate::app::AppModel;

pub const TITLE: &str = "구동기 설정";

pub struct AppSettingsPage {
    _model: Entity<AppModel>,
}

impl AppSettingsPage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, _: &mut Context<Self>) -> Self {
        AppSettingsPage { _model: model }
    }
}

impl Render for AppSettingsPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        super::stand_in("app_settings")
    }
}
