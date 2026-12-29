//! The settings of a server: how it is started, and one tab for each of its
//! settings files.
//!
//! The page only reads [`AppModel`] and asks the backend. What the user changes
//! stays in the page until [저장] or [되돌리기], also while the files are read
//! again; the shell asks the page before any of it would be lost.

use std::collections::{HashMap, HashSet};

use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Subscription, Window, component::input::InputEvent,
    div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    config::{ConfigFile, Document, Format},
    model::ServerConfig,
    run::RunState,
};
use mcsm_ui::{
    IconName, InputState, Rise as _, Surface, TabItem, arriving_in, tabs, text_input, tokens::size,
};

use crate::{
    app::{AppModel, Page},
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::Left,
};

mod bars;
mod controls;
mod copy;
mod core;
mod file;
mod gone;
mod java;
mod list;
mod raw;
mod remove;
mod run;
mod save;
mod search;

pub(crate) use self::core::{JAVA, OLDER, WOULD_EXCEED, unheld, warning};
pub use copy::{CopyDemo, show_copy_demo};
pub(crate) use copy::{not_copyable, open_copy};
pub use remove::{AskFirst, broken_buttons};
pub(crate) use remove::{forget, held, no_inline, once, removable, trash};
pub(crate) use run::wrong_name;

use file::{FileTab, Lost, tab_label};

pub const TITLE: &str = "설정";

const PROPERTIES: &str = "server.properties";
const LINKED: &str = "링크로 연결된 설정 파일은 여기서 고치지 않습니다";

/// The files that were read, with what became of each.
type Read = Vec<(ConfigFile, mcsm_core::Result<Document>)>;

/// The files, and whether there are more behind links.
async fn read_files(backend: &dyn Backend, id: &str) -> (Read, bool) {
    let mut linked = backend.config_links(id).await;
    let mut files = backend.config_files(id).await;
    // What a server without the file starts with can be set as well.
    if !files.iter().any(|file| file.path == PROPERTIES) {
        files.insert(
            0,
            ConfigFile {
                path: PROPERTIES.to_string(),
                label: PROPERTIES.to_string(),
                format: Format::Properties,
            },
        );
    }
    let mut read = Vec::new();
    for file in files {
        let document = backend.read_config(id, &file).await;
        // It was not among them for being a link, not for being missing.
        if file.path == PROPERTIES && matches!(document, Err(mcsm_core::Error::Link { .. })) {
            linked = true;
            continue;
        }
        read.push((file, document));
    }
    (read, linked)
}

pub struct SettingsPage {
    model: Entity<AppModel>,
    /// The server whose settings these are.
    server: Option<String>,
    /// How it was when it could be read last.
    known: Option<ServerConfig>,
    /// Whether it was running, and whether the page was in front, at the last
    /// look.
    up: bool,
    front: bool,
    tabs: Vec<FileTab>,
    /// The file of the open tab; `None` for the tab of the start.
    open: Option<String>,
    /// Number of the latest refresh. Starting a save invalidates it.
    reading: u64,
    /// Some settings files are behind links, which are not followed.
    linked: bool,
    /// Counts the servers the page turned to: what was asked during an earlier
    /// stay does not touch what is typed in this one.
    visit: u64,
    search: Entity<InputState>,
    list: list::FileList,
    run: run::RunTab,
    /// The files that are shown as text, by path.
    raws: HashMap<String, raw::Raw>,
    /// What the last save ended with.
    said: Option<&'static str>,
    /// Numbers each reading for the text of a file.
    asks: u64,
    /// The number of the newest of them for each file, by path.
    newest: HashMap<String, u64>,
    /// Counts the tabs the user chose.
    picked: u64,
    /// Why a file was not read as text, by path.
    unread: Option<(String, String)>,
    /// What a new read of a file meant for the user's changes.
    notes: Vec<String>,
    failures: Vec<String>,
    /// The servers with writes or a post-save read still under way.
    saves: HashSet<String>,
    /// What waits for a save to end before it leaves, by the server saved.
    waiting: Vec<(String, Left)>,
    /// Why the server could not be removed.
    removal: Option<Notice>,
    /// The latest asking for the Java choice that was seen.
    run_asked: u64,
    /// How much had been done to players when the files were last asked for.
    people_seen: u64,
    /// What the line of the core knows.
    core: core::CoreRow,
    _search_heard: Subscription,
}

impl SettingsPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        cx.observe_window_visibility(window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("설정 찾기"));
        let heard = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        list::bind_keys(cx);
        let run_asked = model.read(cx).run_settings_asked();
        let mut page = SettingsPage {
            server: None,
            known: None,
            up: false,
            front: false,
            tabs: Vec::new(),
            open: None,
            reading: 0,
            linked: false,
            visit: 0,
            search,
            list: list::FileList::new(),
            run: run::RunTab::new(window, cx),
            raws: HashMap::new(),
            said: None,
            asks: 0,
            newest: HashMap::new(),
            picked: 0,
            unread: None,
            notes: Vec::new(),
            failures: Vec::new(),
            saves: HashSet::new(),
            waiting: Vec::new(),
            removal: None,
            run_asked,
            people_seen: 0,
            core: core::CoreRow::default(),
            _search_heard: heard,
            model,
        };
        page.sync(window, cx);
        page
    }

    /// Takes over what became of the chosen server.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let selected = model.selected();
        let view = selected.and_then(|item| item.view());
        // One that cannot be read for a moment keeps what was typed for it.
        let away =
            view.is_none() && selected.is_some_and(|item| Some(&item.id) == self.server.as_ref());
        let id = selected
            .filter(|_| view.is_some() || away)
            .map(|item| item.id.clone());
        let up = view.is_some_and(|view| matches!(view.state, RunState::Running { .. }));
        let known = view.map(|view| view.config.clone());
        let going = selected.is_some_and(|item| model.removing(&item.id));
        // Why it could not be removed is of the try before.
        if going {
            self.removal = None;
        }
        let front = model.page() == Page::Settings
            && !model.quitting()
            && window.is_visible()
            && !away
            && !going;
        let asked = model.run_settings_asked();
        // The switch of the whitelist is one of the settings.
        let switched = model.people_changes() != self.people_seen;

        let other = id != self.server;
        // A change of the core, or its undo, leaves other files.
        let recored = !other
            && known
                .as_ref()
                .zip(self.known.as_ref())
                .is_some_and(|(now, before)| {
                    self::core::core_of(now) != self::core::core_of(before)
                });
        if other {
            self.forget_server(window, cx);
            self.server = id;
        }
        self.known = known.or(self.known.take());
        // The server has made its files by now.
        let started = up && !self.up && !other;
        self.up = up;
        let appeared = front && !self.front;
        self.front = front;
        if !front {
            self.list.hide_secrets();
            // The visit is over, and what it asked for is not wanted any more.
            self.newest.clear();
        }
        if asked != self.run_asked {
            self.run_asked = asked;
            self.open = None;
            self.picked += 1;
            self.search
                .update(cx, |search, cx| search.set_value("", window, cx));
            self.run.show_java();
        }
        if front && (other || appeared || started || recored) {
            // Whether the server has made its files is in what is read anew.
            let unready = self.config(cx).is_some_and(|config| !config.settings_ready);
            if started || unready {
                self.model.update(cx, |model, cx| model.reload(cx));
            }
            self.read(window, cx);
            self.look_up(window, cx);
        } else if front && switched {
            self.read(window, cx);
        }
        self.follow_core(window, cx);
        self.fill_run(window, cx);
        self.tell(cx);
        cx.notify();
    }

    /// Everything that belongs to one server.
    fn forget_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.known = None;
        self.tabs.clear();
        self.open = None;
        self.reading += 1;
        self.linked = false;
        self.visit += 1;
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.list = list::FileList::new();
        self.run.forget();
        self.raws.clear();
        self.said = None;
        self.newest.clear();
        self.unread = None;
        self.notes.clear();
        self.failures.clear();
        self.removal = None;
        self.core.forget();
    }

    /// Looks for the settings files again and reads them.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone().filter(|_| !self.saving()) else {
            return;
        };
        self.reading += 1;
        let asked = self.reading;
        self.people_seen = self.model.read(cx).people_changes();
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            let (read, linked) = read_files(backend.as_ref(), &id).await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.reading == asked {
                    page.linked = linked;
                    page.apply(read, window, cx);
                }
            });
        })
        .detach();
    }

    /// Reads the files again, as a visit does, for what was gone to be found.
    fn look_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.failures.clear();
        self.read(window, cx);
        cx.notify();
    }

    /// Puts what was read into the tabs. Those that are there keep what the
    /// user changed.
    fn apply(&mut self, read: Read, window: &mut Window, cx: &mut Context<Self>) {
        let mut before: HashMap<String, FileTab> = std::mem::take(&mut self.tabs)
            .into_iter()
            .map(|tab| (tab.file.path.clone(), tab))
            .collect();
        for (file, document) in read {
            let mut tab = before
                .remove(&file.path)
                .unwrap_or_else(|| FileTab::new(file.clone(), tab_label(&file.path)));
            // It is among the files.
            tab.gone = false;
            match document {
                Ok(document) => {
                    let lost = tab.take(document);
                    self.note(lost);
                }
                Err(error) => {
                    tracing::warn!(kind = kind_of(&error), "cannot read a settings file");
                    let why = explain(&error);
                    // What the user typed stays, with the entries it is of.
                    if tab.edits.is_empty() {
                        tab.unreadable = Some(why);
                        tab.document = None;
                        tab.rows.clear();
                    } else {
                        self.notes.push(format!(
                            "'{}' 탭의 파일을 다시 읽지 못했습니다. {}",
                            tab.label, why.what
                        ));
                    }
                }
            }
            // A text nobody typed in shows the file as it is now.
            if let Some(raw) = self.raws.get_mut(&tab.file.path)
                && let Some(document) = &tab.document
            {
                raw.refresh(document.text(), window, cx);
            }
            self.tabs.push(tab);
        }
        // What is left has no file any more. What was typed for it is the
        // user's to drop.
        for (path, mut tab) in before {
            let typed = self.raws.get(&path).is_some_and(|raw| raw.dirty(cx));
            if typed || !tab.edits.is_empty() {
                tab.gone = true;
                self.tabs.push(tab);
            }
        }
        self.tabs.sort_by_key(|tab| rank(&tab.file.path));
        let there = |path: &String| self.tabs.iter().any(|tab| tab.file.path == *path);
        self.raws.retain(|path, _| there(path));
        if self.open.as_ref().is_some_and(|path| !there(path)) {
            self.open = None;
        }
        if let Some(path) = self.open.clone() {
            self.text_only(&path, window, cx);
        }
        self.tell(cx);
        cx.notify();
    }

    fn note(&mut self, lost: Lost) {
        for (names, said) in [
            (
                lost.gone,
                "파일에서 없어진 항목이 있습니다. 바꾼 값은 남아 있습니다",
            ),
            (
                lost.changed,
                "서버도 바꾼 항목입니다. 저장하면 내 값이 남습니다",
            ),
        ] {
            if !names.is_empty() {
                self.notes.push(format!("{said}: {}", names.join(", ")));
            }
        }
    }

    fn config(&self, cx: &Context<Self>) -> Option<ServerConfig> {
        let model = self.model.read(cx);
        let item = model.selected()?;
        (Some(&item.id) == self.server.as_ref()).then(|| {
            let now = item.view().map(|view| view.config.clone());
            now.or_else(|| self.known.clone())
        })?
    }

    /// The changes of all tabs: each entry, and each file changed as text.
    fn count(&self, cx: &Context<Self>) -> usize {
        let run = self.config(cx).map_or(0, |config| self.run.count(&config));
        let entries: usize = self.tabs.iter().map(|tab| tab.edits.len()).sum();
        let texts = self.raws.values().filter(|raw| raw.dirty(cx)).count();
        run + entries + texts
    }

    /// Those of the changes that have no place to be saved to.
    fn unsavable(&self, cx: &Context<Self>) -> usize {
        let entries: usize = self.tabs.iter().map(FileTab::unsavable).sum();
        entries + self.texts_of_gone(cx)
    }

    /// Those of them whose file or entry is gone, and may be back.
    fn lost(&self, cx: &Context<Self>) -> usize {
        let entries: usize = self.tabs.iter().map(FileTab::lost).sum();
        entries + self.texts_of_gone(cx)
    }

    fn texts_of_gone(&self, cx: &Context<Self>) -> usize {
        let gone = |path: &str| self.tab(path).is_some_and(|tab| tab.gone);
        let texts = self
            .raws
            .iter()
            .filter(|(path, raw)| gone(path) && raw.dirty(cx));
        texts.count()
    }

    /// Whether something the user typed cannot be saved.
    fn invalid(&self, cx: &Context<Self>) -> bool {
        let run = self
            .config(cx)
            .is_some_and(|config| self.run.wrong(&config));
        // What is wrong for a file that is gone holds nothing else back.
        run || self.tabs.iter().any(|tab| !tab.gone && tab.wrong())
    }

    /// Whether the server that is shown is being saved.
    fn saving(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|id| self.saves.contains(id))
    }

    /// Tells the model whether leaving has to ask, or wait.
    fn tell(&self, cx: &mut Context<Self>) {
        // Only the page in front may speak for the page in front.
        if self.model.read(cx).page() == Page::Settings {
            let edited = self.count(cx) > 0 || self.saving();
            self.model.update(cx, |model, _| model.set_edited(edited));
        }
    }

    /// The user changed something.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.said = None;
        // What a save ran into is over once something else is typed.
        self.failures.clear();
        self.unread = None;
        self.tell(cx);
        cx.notify();
    }

    fn query(&self, cx: &Context<Self>) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    fn open_tab(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.list.hide_secrets();
        self.picked += 1;
        self.open = path.clone();
        if let Some(path) = path {
            self.text_only(&path, window, cx);
        }
        cx.notify();
    }

    /// A file that no form can show is opened as text.
    fn text_only(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .tab(path)
            .is_some_and(|tab| tab.file.format == Format::Raw);
        if raw && !self.raws.contains_key(path) {
            self.open_raw(path.to_string(), false, window, cx);
        }
    }

    fn tab(&self, path: &str) -> Option<&FileTab> {
        self.tabs.iter().find(|tab| tab.file.path == path)
    }

    fn tab_mut(&mut self, path: &str) -> Option<&mut FileTab> {
        self.tabs.iter_mut().find(|tab| tab.file.path == path)
    }

    /// Takes back all that is not saved, in every tab. A tab of a file that is
    /// gone has nothing else and goes.
    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.retain(|tab| !tab.gone);
        let there = |path: &String| self.tabs.iter().any(|tab| tab.file.path == *path);
        self.raws.retain(|path, _| there(path));
        if self.open.as_ref().is_some_and(|path| !there(path)) {
            self.open = None;
        }
        for tab in &mut self.tabs {
            tab.discard();
        }
        for raw in self.raws.values_mut() {
            raw.undo(window, cx);
        }
        self.run.undo();
        self.notes.clear();
        self.failures.clear();
        self.fill_run(window, cx);
        self.changed(cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        match (event.keystroke.key.as_str(), modifiers.control) {
            ("s", true) if !modifiers.shift && !modifiers.alt => self.save(None, window, cx),
            ("escape", false) if !self.query(cx).is_empty() => {
                self.search
                    .update(cx, |search, cx| search.set_value("", window, cx));
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn tab_row(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let items: Vec<TabItem> = std::iter::once(TabItem::new("서버 실행"))
            .chain(
                self.tabs
                    .iter()
                    .map(|tab| TabItem::new(tab.label.clone()).tooltip(tab.file.path.clone())),
            )
            .collect();
        let selected = self.open.as_ref().map_or(0, |open| {
            let at = self.tabs.iter().position(|tab| tab.file.path == *open);
            at.map_or(0, |at| at + 1)
        });
        let page = cx.entity().downgrade();
        // A search is over every file: no tab is what is seen.
        let row = tabs("settings-tabs", &items, selected)
            .name("설정 파일")
            .none_chosen(!self.query(cx).is_empty())
            .on_select(move |ix, window, cx| {
                let _ = page.update(cx, |page, cx| {
                    let path = ix
                        .checked_sub(1)
                        .and_then(|at| page.tabs.get(at))
                        .map(|tab| tab.file.path.clone());
                    page.open_tab(path, window, cx);
                });
            });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::SETTINGS_TABS_GAP)
            .mb(size::SETTINGS_TABS_BELOW)
            .child(div().flex_1().min_w_0().child(row))
            .child(
                div().w(size::SETTINGS_SEARCH).flex_none().child(
                    text_input(&self.search, "설정 찾기", Surface::Main).icon(IconName::Search),
                ),
            )
    }
}

/// Where a file's tab stands: the game's own first, then Paper's, then the
/// others.
fn rank(path: &str) -> usize {
    const ORDER: [&str; 9] = [
        PROPERTIES,
        "config/paper-global.yml",
        "config/paper-world-defaults.yml",
        "paper.yml",
        "purpur.yml",
        "bukkit.yml",
        "spigot.yml",
        "commands.yml",
        "arclight.conf",
    ];
    ORDER
        .iter()
        .position(|known| *known == path)
        .unwrap_or(ORDER.len())
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_none() {
            return div().into_any_element();
        }
        let query = self.query(cx);
        let shown = (self.open.clone(), query.is_empty());
        let arrived = arriving_in("settings-tab", self.server.clone(), shown, window, cx);
        let body = if !query.is_empty() {
            let items = search::items(&self.tabs, &self.raws, &query, cx);
            self.list_view(format!("?{query}"), items, cx)
        } else if let Some(path) = self.open.clone() {
            if self.raws.contains_key(&path) {
                self.raw_view(&path, cx)
            } else if self.tab(&path).is_some_and(|tab| tab.gone) {
                self.gone_view(&path, cx)
            } else {
                let items = self.tab(&path).map(list::items).unwrap_or_default();
                self.list_view(path, items, cx)
            }
        } else {
            self.run_view(window, cx)
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_key))
            .child(self.tab_row(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .risen(arrived, size::ARRIVE)
                    .child(body),
            )
            .when(self.linked, |this| {
                this.child(
                    div()
                        .flex_none()
                        .mt(size::SETTINGS_NOTE_ABOVE)
                        .child(run::note("settings-linked", LINKED)),
                )
            })
            .when_some(self.footer(cx), |this, footer| this.child(footer))
            .child(self.save_bar(cx))
            .into_any_element()
    }
}
