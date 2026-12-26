//! The overview of a server: state, curves, console and players.
//! A stand-in until its own task fills it.

use gpui_kit::{Context, Entity, IntoElement, Render, Window};

use crate::app::AppModel;

pub const TITLE: &str = "현황";

pub struct OverviewPage {
    _model: Entity<AppModel>,
}

impl OverviewPage {
    pub fn new(model: Entity<AppModel>, _: &mut Window, _: &mut Context<Self>) -> Self {
        OverviewPage { _model: model }
    }
}

impl Render for OverviewPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        super::stand_in("overview")
    }
}
