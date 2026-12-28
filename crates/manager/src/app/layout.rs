//! The order of the listed servers and their folders, as the screens read and
//! change them.
//!
//! Changes are queued and replayed over the last backend-confirmed [`Layout`]
//! so that each change shows at once, saves run in order, and a failed save
//! reverts only itself without losing a later change.

use std::collections::VecDeque;

use gpui_kit::{Context, Task};
use mcsm_core::layout::{Layout, LayoutChange};

use super::AppModel;
use crate::messages::{explain, kind_of};

/// Initial state of the home page for `--demo home-*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeDemo {
    Search(&'static str),
    Running,
    /// The menu of a server, on the home page and in the row of servers.
    Menu,
    RailMenu,
    /// Its name being changed, in both places.
    Rename,
    RailRename,
    Delete,
    /// An open folder of the row of servers scrolled into view, the name of a
    /// folder being changed there, and the two marks of a drag.
    FolderOpen,
    FolderRename,
    DragBar,
    DragFolder,
}

#[derive(Default)]
pub(super) struct LayoutState {
    /// Layout shown to the screens (`confirmed` fitted with `pending` replayed).
    shown: Layout,
    /// Layout as last confirmed by the backend.
    confirmed: Layout,
    /// Whether `confirmed` has been populated from the backend at least once.
    loaded: bool,
    /// Queued changes not yet confirmed by the backend, oldest first.
    pub(super) pending: VecDeque<LayoutChange>,
    /// Active drain task while `pending` is non-empty.
    draining: Option<Task<()>>,
    /// Request counter so stale reads do not overwrite newer state.
    asked: u64,
    /// Optional initial state for `--demo home-*`.
    demo: Option<HomeDemo>,
}

impl AppModel {
    /// Reads the saved layout from the backend.
    pub(super) fn load_layout(&mut self, cx: &mut Context<Self>) {
        if !self.layout.pending.is_empty() {
            return;
        }
        self.layout.asked += 1;
        let asked = self.layout.asked;
        let loaded = self.backend.layout();
        cx.spawn(async move |this, cx| {
            let loaded = loaded.await;
            let _ = this.update(cx, |model, cx| {
                if model.layout.asked != asked || !model.layout.pending.is_empty() {
                    return;
                }
                model.layout.loaded = true;
                model.layout.confirmed = loaded;
                model.sync_layout();
                cx.notify();
            });
        })
        .detach();
    }

    /// Re-fits the displayed layout to the current `servers()`.
    pub(super) fn sync_layout(&mut self) {
        let listed: Vec<String> = self.servers.iter().map(|item| item.id.clone()).collect();
        let mut shown = self.layout.confirmed.clone();
        shown.fit(&listed);
        for change in &self.layout.pending {
            let _ = shown.apply(change);
        }
        shown.fit(&listed);
        self.layout.shown = shown;
    }

    /// The order of the servers and their folders, always fitted to `servers()`.
    pub fn layout(&self) -> &Layout {
        &self.layout.shown
    }

    /// Sets the initial home page demo state for `--demo home-*`.
    pub fn set_home_demo(&mut self, demo: HomeDemo, cx: &mut Context<Self>) {
        self.layout.demo = Some(demo);
        cx.notify();
    }

    pub(crate) fn home_demo(&self) -> Option<HomeDemo> {
        self.layout.demo
    }

    /// Applies `change` at once on screen and saves it in order behind any
    /// earlier changes. A failed save reverts only that change and notifies the
    /// user.
    pub fn change_layout(&mut self, change: LayoutChange, cx: &mut Context<Self>) {
        // What the screen shows before the saved layout is read is not the
        // order that a change would be saved against.
        if self.quitting() || !self.layout.loaded {
            return;
        }
        // Any earlier read in flight is now stale.
        self.layout.asked += 1;
        self.layout.pending.push_back(change);
        self.sync_layout();
        cx.notify();

        if self.layout.draining.is_some() {
            return;
        }
        let backend = self.backend.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                let next = this.read_with(cx, |model, _| model.layout.pending.front().cloned());
                let change = match next {
                    Ok(Some(change)) => change,
                    Ok(None) => {
                        let _ = this.update(cx, |model, cx| {
                            model.layout.draining = None;
                            cx.notify();
                        });
                        break;
                    }
                    Err(_) => break,
                };

                let saved = backend.change_layout(change).await;
                let updated = this.update(cx, |model, cx| {
                    model.layout.pending.pop_front();
                    match saved {
                        Ok(layout) => {
                            model.layout.confirmed = layout;
                        }
                        Err(error) => {
                            tracing::warn!(kind = kind_of(&error), "cannot save the layout");
                            model.fail("순서를 저장하지 못했습니다", vec![explain(&error)], cx);
                        }
                    }
                    model.sync_layout();
                    cx.notify();
                    if model.quit_asked && model.written() {
                        model.leave(cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        self.layout.draining = Some(task);
    }
}
