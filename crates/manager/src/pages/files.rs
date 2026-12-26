//! The files of a server's folder.
//! A stand-in until its own task fills it.

use gpui_kit::{Context, Entity, IntoElement, Render, Window};

use crate::app::AppModel;

pub const TITLE: &str = "파일";

pub struct FilesPage {
    _model: Entity<AppModel>,
}

impl FilesPage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, _: &mut Context<Self>) -> Self {
        FilesPage { _model: model }
    }
}

impl Render for FilesPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        super::stand_in("files")
    }
}
