//! What a server uses: CPU, memory, disk and network.
//! A stand-in until its own task fills it.

use gpui_kit::{Context, Entity, IntoElement, Render, Window};

use crate::app::AppModel;

pub const TITLE: &str = "성능";

pub struct PerformancePage {
    _model: Entity<AppModel>,
}

impl PerformancePage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, _: &mut Context<Self>) -> Self {
        PerformancePage { _model: model }
    }
}

impl Render for PerformancePage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        super::stand_in("performance")
    }
}
