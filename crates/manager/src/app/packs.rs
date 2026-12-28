//! The modpacks of the listed servers, between the screens and the backend:
//! what is known and done of the pack of each. It lives as long as the app, so
//! that nothing is lost when a page is left. What is chosen for a server that
//! is yet to be made is in [`super::pack_form`].

use std::collections::HashMap;

use gpui_kit::Context;
use mcsm_core::{
    Error,
    content::modrinth::{Query, Sort, Version, What},
    packs::{PackAbout, PackChanged, PackUndo, Source},
};

use super::{AppModel, Narrow, Page};
use crate::{
    messages::{explain, kind_of},
    pages::object,
};

/// What `--demo` shows of the modpacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackDemo {
    /// "모드팩" of the page for adding a server.
    Find,
    /// The first pack that is found is chosen there.
    Form,
    /// What is in the pack of a server is listed.
    Open,
    /// The question of its update is up.
    Update,
    /// It was updated, and the window of what was replaced is up.
    Settings,
}

/// What is known of the pack of one server.
#[derive(Default)]
pub(crate) struct ServerPack {
    /// `None` for a server that was made of no pack, and before it is read.
    pub(crate) about: Option<PackAbout>,
    /// The newer version Modrinth has.
    pub(crate) newer: Option<Version>,
    pub(crate) undo: Option<PackUndo>,
    /// The places of the user's own files that updates set aside.
    pub(crate) kept: Vec<String>,
    /// What the last update changed that the user has not looked at.
    pub(crate) changed: Option<PackChanged>,
    /// It is being updated or taken back.
    pub(crate) busy: bool,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    asked: u64,
}

/// A kept file the files page is to show.
pub(crate) struct KeptAt {
    /// It is asked anew with each number.
    pub(crate) number: u64,
    pub(crate) server: String,
    pub(crate) name: String,
}

#[derive(Default)]
pub(super) struct PackState {
    servers: HashMap<String, ServerPack>,
    kept_at: Option<KeptAt>,
    asked: u64,
    demo: Option<PackDemo>,
}

impl AppModel {
    /// Opens what `demo` is of; the page does the rest once it has its lists.
    pub fn show_pack_demo(&mut self, demo: PackDemo, cx: &mut Context<Self>) {
        if !matches!(demo, PackDemo::Find | PackDemo::Form) {
            self.packs.demo = Some(demo);
            self.open(Page::Content, cx);
            return;
        }
        self.open(Page::AddServer, cx);
        let form = self.pack_form.clone();
        form.update(cx, |form, cx| form.set_front(true, cx));
        if demo == PackDemo::Form {
            let query = Query {
                text: String::new(),
                fit: None,
                what: What::Pack {
                    game: None,
                    loaders: Vec::new(),
                },
                with: Vec::new(),
                without: Vec::new(),
                sort: Sort::Relevance,
                offset: 0,
            };
            let found = self.backend.search_content(query);
            cx.spawn(async move |_, cx| {
                let found = found.await.ok();
                if let Some(hit) = found.and_then(|page| page.hits.into_iter().next()) {
                    form.update(cx, |form, cx| {
                        form.choose_found(&hit, Narrow::default(), cx);
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn take_pack_demo(&mut self) -> Option<PackDemo> {
        self.packs.demo.take()
    }

    pub(crate) fn server_pack(&self, id: &str) -> Option<&ServerPack> {
        self.packs
            .servers
            .get(id)
            .filter(|pack| pack.about.is_some())
    }

    /// Whether the pack of a server has a newer version.
    pub(crate) fn pack_updates(&self, id: &str) -> usize {
        usize::from(
            self.server_pack(id)
                .is_some_and(|pack| pack.newer.is_some()),
        )
    }

    /// Reads what there is to know of the pack of a server, and asks for a
    /// newer version of it.
    pub(crate) fn read_pack(&mut self, id: &str, cx: &mut Context<Self>) {
        let pack = self.packs.servers.entry(id.to_string()).or_default();
        pack.asked += 1;
        let asked = pack.asked;
        let id = id.to_string();
        let about = self.backend.pack_about(&id);
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let about = about.await;
            let of_modrinth = about.as_ref().is_some_and(|about| about.project.is_some());
            let was_made = about.is_some();
            let current = this.update(cx, |model, cx| {
                let pack = model.current_read(&id, asked)?;
                if pack.about != about {
                    // What was told of another version is not of this one.
                    if pack.about.is_some() {
                        pack.newer = None;
                    }
                    pack.about = about;
                    cx.notify();
                }
                Some(())
            });
            if !matches!(current, Ok(Some(()))) || !was_made {
                return;
            }
            let (undo, kept) = (backend.pack_undo(&id), backend.kept_files(&id));
            let (undo, kept) = (undo.await, kept.await);
            let _ = this.update(cx, |model, cx| {
                if let Some(pack) = model.current_read(&id, asked) {
                    pack.undo = undo;
                    pack.kept = kept;
                    cx.notify();
                }
            });
            if !of_modrinth {
                return;
            }
            let newer = backend.newer_pack(&id).await;
            let _ = this.update(cx, |model, cx| {
                let Some(pack) = model.current_read(&id, asked) else {
                    return;
                };
                match newer {
                    Ok(newer) => {
                        pack.newer = newer;
                        cx.notify();
                    }
                    Err(error) => tracing::info!(
                        server = %id,
                        kind = kind_of(&error),
                        "cannot look for a newer pack"
                    ),
                }
            });
        })
        .detach();
    }

    fn current_read(&mut self, id: &str, asked: u64) -> Option<&mut ServerPack> {
        let pack = self.packs.servers.get_mut(id)?;
        (pack.asked == asked).then_some(pack)
    }

    /// Exchanges the pack of a server for the version `to`. The answer counts
    /// wherever the user is by then.
    pub(crate) fn update_pack(
        &mut self,
        id: &str,
        to: Version,
        may_stop: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self
            .server_pack(id)
            .filter(|pack| !pack.busy)
            .and_then(|pack| pack.about.as_ref()?.project.clone())
        else {
            return;
        };
        let source = Source::Modrinth {
            project,
            version: to,
        };
        let done = self.backend.update_pack(id, source, may_stop);
        let backend = self.backend.clone();
        self.set_pack_busy(id, true, cx);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            // With what it set aside, so that each file of the report can be
            // opened as soon as the report is there.
            let kept = backend.kept_files(&id).await;
            let _ = this.update(cx, |model, cx| {
                model.set_pack_busy(&id, false, cx);
                match done {
                    Ok(changed) => {
                        if let Some(pack) = model.packs.servers.get_mut(&id) {
                            // What is noted of it is of another version now.
                            pack.newer = None;
                            pack.kept = kept;
                            let left = !changed.settings_kept.is_empty()
                                || !changed.mods_kept.is_empty()
                                || !changed.mods_off.is_empty();
                            pack.changed = left.then_some(changed);
                        }
                        model.say(&id, "업데이트했습니다", cx);
                    }
                    // The user's own doing, in the downloads.
                    Err(Error::Cancelled) => {}
                    Err(error) => model.pack_failed(&id, "업데이트하지 못했습니다", &error, cx),
                }
                model.read_pack(&id, cx);
            });
        })
        .detach();
    }

    /// Takes the last update of the pack back.
    pub(crate) fn undo_pack(
        &mut self,
        id: &str,
        undo: PackUndo,
        may_stop: bool,
        cx: &mut Context<Self>,
    ) {
        if self.server_pack(id).is_none_or(|pack| pack.busy) {
            return;
        }
        let done = self.backend.undo_pack(id, undo, may_stop);
        self.set_pack_busy(id, true, cx);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |model, cx| {
                model.set_pack_busy(&id, false, cx);
                match done {
                    Ok(()) => {
                        if let Some(pack) = model.packs.servers.get_mut(&id) {
                            pack.newer = None;
                            pack.changed = None;
                        }
                        model.say(&id, "되돌렸습니다", cx);
                    }
                    Err(Error::Cancelled) => {}
                    Err(error) => model.pack_failed(&id, "되돌리지 못했습니다", &error, cx),
                }
                model.read_pack(&id, cx);
            });
        })
        .detach();
    }

    fn set_pack_busy(&mut self, id: &str, busy: bool, cx: &mut Context<Self>) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.busy = busy;
            cx.notify();
        }
    }

    fn pack_failed(&mut self, id: &str, title: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(server = %id, kind = kind_of(error), "cannot change the modpack");
        let title = match self.selected.as_deref() == Some(id) {
            true => title.to_string(),
            false => {
                let name = self.name_of(id);
                format!("'{name}'{} {title}", object(&name))
            }
        };
        self.fail(&title, vec![explain(error)], cx);
    }

    /// Says what was done, if the page of contents of that server is in front.
    fn say(&mut self, id: &str, said: &'static str, cx: &mut Context<Self>) {
        if self.page != Page::Content || self.selected.as_deref() != Some(id) {
            return;
        }
        if let Some(window) = self.window {
            let _ = window.update(cx, |_, window, cx| {
                mcsm_ui::toast(said).show(window, cx);
            });
        }
    }

    /// The window about what was set aside was answered: it is not shown of
    /// itself again.
    pub(crate) fn seen_pack_changes(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.changed = None;
            cx.notify();
        }
    }

    /// Sends the kept files of the user's own to the Recycle Bin.
    pub(crate) fn forget_kept(&mut self, id: &str, cx: &mut Context<Self>) {
        let done = self.backend.forget_kept_files(id);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |model, cx| {
                match done {
                    Ok(()) => model.seen_pack_changes(&id, cx),
                    Err(error) => {
                        model.pack_failed(&id, "휴지통으로 보내지 못했습니다", &error, cx);
                    }
                }
                model.read_pack(&id, cx);
            });
        })
        .detach();
    }

    /// Shows a kept file of the server on the files page, to be read only.
    pub(crate) fn open_kept(&mut self, server: &str, name: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(server) {
            return;
        }
        self.packs.asked += 1;
        self.packs.kept_at = Some(KeptAt {
            number: self.packs.asked,
            server: server.to_string(),
            name,
        });
        self.open(Page::Files, cx);
    }

    pub(crate) fn kept_at(&self) -> Option<&KeptAt> {
        self.packs.kept_at.as_ref()
    }

    /// Whether a server is on, so that changing its pack has to stop it.
    pub(crate) fn is_on(&self, id: &str) -> bool {
        self.servers
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.view())
            .is_some_and(|view| !view.state.is_off())
    }
}
