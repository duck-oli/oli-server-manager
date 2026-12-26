//! Making a new server, or adding a folder that has one.
//! A stand-in until its own task fills it.

use gpui_kit::{Context, Entity, IntoElement, Render, Window};

use crate::app::AppModel;

pub const TITLE: &str = "서버 추가";

pub struct AddServerPage {
    _model: Entity<AppModel>,
}

impl AddServerPage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, _: &mut Context<Self>) -> Self {
        AddServerPage { _model: model }
    }
}

impl Render for AddServerPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        super::stand_in("add_server")
    }
}
