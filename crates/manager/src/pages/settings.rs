//! The settings files of a server.
//! A stand-in until its own task fills it.

use gpui_kit::{Context, Entity, IntoElement, Render, Window};

use crate::app::AppModel;

pub const TITLE: &str = "설정";

pub struct SettingsPage {
    _model: Entity<AppModel>,
}

impl SettingsPage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, _: &mut Context<Self>) -> Self {
        SettingsPage { _model: model }
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        super::stand_in("settings")
    }
}
