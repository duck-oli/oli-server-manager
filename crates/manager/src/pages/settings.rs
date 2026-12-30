//! The settings of a server: how it is started, and its settings files, with
//! the game's own by section, listed at the left.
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
use mcsm_ui::{IconName, InputState, Rise as _, Surface, arriving_in, text_input, tokens::size};

use crate::{
    app::{AppModel, Page},
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::{Left, clearing, nothing_found},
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
mod side;

pub(crate) use self::core::{
    JAVA, OLDER, WOULD_EXCEED, not_changeable, open_named_core, unheld, warning,
};
pub use copy::{CopyDemo, show_copy_demo};

/// What `--demo settings-*` shows of the page once the files are read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsDemo {
    /// The last section of the game's settings.
    More,
    Search,
    Run,
    /// A number that is none, in the first section.
    Wrong,
    /// The file of all of Paper.
    Paper,
}
pub(crate) use copy::{not_copyable, open_copy};
pub use remove::{AskFirst, broken_buttons};
pub(crate) use remove::{forget, held, no_inline, once, removable, trash};
pub(crate) use run::wrong_name;

use file::{FileTab, Lost, tab_label};
use list::Item;
use side::Open;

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
    open: Open,
    /// The names of the server's worlds, in small letters, once they are read.
    worlds: Option<Vec<String>>,
    /// Number of the latest look for them.
    looked: u64,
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
    /// Counts what the user chose in the list.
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
            open: Open::Common,
            worlds: None,
            looked: 0,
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
            self.open = Open::Run;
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
        self.open = Open::Common;
        self.worlds = None;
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
        self.read_worlds(window, cx);
    }

    /// Looks which worlds there are, for what is said of a new name.
    fn read_worlds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        let visit = self.visit;
        self.looked += 1;
        let asked = self.looked;
        let worlds = self.model.read(cx).backend().worlds(&id);
        cx.spawn_in(window, async move |page, cx| {
            let worlds = worlds.await;
            let _ = page.update(cx, |page, cx| {
                if page.visit == visit && page.looked == asked {
                    // Without them nothing is said of a name.
                    page.worlds = worlds.ok().map(|worlds| {
                        let names = worlds.into_iter().map(|world| world.name);
                        names.map(|name| name.to_lowercase()).collect()
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// What a restart does with a new name of the world. Windows takes a name
    /// in any letters.
    fn world_told(&self, name: &str) -> Option<String> {
        let name = name.trim();
        // Only the folders right in the server's are looked at: of a name that
        // goes further in, nothing is known.
        let known = !name.is_empty() && !name.contains(['/', '\\']);
        let worlds = self.worlds.as_ref().filter(|_| known)?;
        let does = if worlds.contains(&name.to_lowercase()) {
            "엽니다"
        } else {
            "새로 만듭니다"
        };
        Some(format!("다시 시작하면 '{name}' 월드를 {does}."))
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
                            "'{}' 파일을 다시 읽지 못했습니다. {}",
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
        self.settle();
        if let Open::File(path) = self.open.clone() {
            self.text_only(&path, window, cx);
        }
        self.show_settings_demo(window, cx);
        self.tell(cx);
        cx.notify();
    }

    fn show_settings_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(demo) = self.model.update(cx, |model, _| model.take_settings_demo()) else {
            return;
        };
        match demo {
            SettingsDemo::More => self.open_at(Open::Section(side::LAST), window, cx),
            SettingsDemo::Search => self
                .search
                .update(cx, |search, cx| search.set_value("접속", window, cx)),
            SettingsDemo::Run => self.open_at(Open::Run, window, cx),
            SettingsDemo::Wrong => {
                if let Some(tab) = self.tab_mut(PROPERTIES) {
                    tab.typed(&["max-players".to_string()], "abc".to_string());
                }
            }
            SettingsDemo::Paper => {
                self.open_at(
                    Open::File("config/paper-global.yml".to_string()),
                    window,
                    cx,
                );
            }
        }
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

    fn open_at(&mut self, open: Open, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.list.hide_secrets();
        self.picked += 1;
        self.open = open.clone();
        if let Open::File(path) = open {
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
        self.settle();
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
}

/// Where a file stands: the game's own first, then Paper's, then the others.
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
            let mut items = search::items(&self.tabs, &self.raws, &query, cx);
            if self
                .config(cx)
                .is_some_and(|config| search::finds_core(&config, &query))
            {
                // In the order of the list at the left, the server comes first.
                items.splice(0..0, [Item::Group(side::RUN_TITLE.to_string()), Item::Core]);
            }
            if items.is_empty() {
                let clear = clearing(&self.search, cx);
                nothing_found("settings-none", "찾는 설정이 없습니다", clear).into_any_element()
            } else {
                self.list_view(format!("?{query}"), items, cx)
            }
        } else if let Some(path) = self.open_path().map(str::to_string) {
            if self.raws.contains_key(&path) {
                self.raw_view(&path, cx)
            } else if self.tab(&path).is_some_and(|tab| tab.gone) {
                self.gone_view(&path, cx)
            } else {
                let tab = self.tab(&path);
                let items = tab.map(|tab| side::section_rows(tab, &self.open));
                self.list_view(self.open.view(), items.unwrap_or_default(), cx)
            }
        } else {
            self.run_view(window, cx)
        };
        let search = text_input(&self.search, "설정 찾기", Surface::Main).icon(IconName::Search);
        let left = div()
            .w(size::SIDE_WIDTH)
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .mb(size::SETTINGS_SEARCH_BELOW)
                    .child(search),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.side(cx)),
            );
        let right = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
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
            .child(self.save_bar(cx));
        div()
            .size_full()
            .min_h_0()
            .flex()
            .gap(size::SETTINGS_SIDE_GAP)
            .on_key_down(cx.listener(Self::on_key))
            .child(left)
            .child(right)
            .into_any_element()
    }
}
