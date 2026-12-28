//! What the user puts in by hand: the window for it, and what becomes of what
//! is chosen there or let go of on the page. Each file, folder or zip is looked
//! at, what is to be asked about it is asked, one question at a time, and then
//! all mods, plugins and data packs go in as one change. Worlds are copied in
//! one after another. Nothing is put in once the page shows something else.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    AnyElement, AppContext as _, AsyncWindowContext, Context, Entity, ExternalPaths,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    WeakEntity, Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    Error,
    content::{Edit, ItemId, Kind, Looked, Own, Tab, worlds::FoundWorld},
};
use mcsm_ui::{
    BtnStyle, InputState, Surface,
    bar::format_file_size,
    button, dialog,
    fields::InputEvent,
    radio_rows, text_input, toast,
    tokens::StyledText as _,
    tokens::{color, radius, size, text as style},
};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::{ContentPage, Said, text};
use crate::{
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::{files::pointer_is_back, object},
    shell::line,
};

const PROGRAM: &str = "서버에서 실행되는 프로그램입니다. 믿을 수 있는 것만 넣으세요.";
const MAY_NOT_RUN: &str = "이 서버에서 켜지지 않을 수 있습니다.";
const UNFIT: &str = "이 서버에 맞지 않습니다.";

/// One thing that is to be put in.
pub(super) enum Source {
    /// A file, folder or zip of this PC.
    Path(PathBuf),
    /// What was downloaded, and looked at already.
    Looked(Box<Looked>),
}

/// The putting of one drop or choice that is under way.
pub(super) struct Putting {
    number: u64,
    server: String,
    cancel: CancellationToken,
    /// The one that is looked at, and how many there are.
    at: usize,
    of: usize,
    /// The question that stands open.
    asking: Option<DialogId>,
}

impl Drop for Putting {
    /// Also when the window is closed with its page: nobody is left to ask.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Putting {
    /// What the card of the page says of it.
    pub(super) fn words(&self) -> String {
        match self.of {
            1 => "파일을 확인하는 중".to_string(),
            of => format!("파일을 확인하는 중, {} / {of}", self.at + 1),
        }
    }
}

/// What a source turned out to be.
enum Found {
    Worlds(PathBuf, Vec<FoundWorld>),
    Content(Box<Looked>),
    Refused(Notice),
    /// Nothing is to be said or done of it.
    Given(Gone),
}

/// Why nothing more is to be done.
struct Gone;

/// Where the answer to a question goes: the number of the answer and of the
/// choice, or nothing if it was closed without one.
type Answer = oneshot::Sender<Option<(usize, usize)>>;

/// What the server has of the same as a file that is put in.
struct There {
    at: ItemId,
    /// Unknown if the list of the page does not have it.
    kind: Option<Kind>,
    name: String,
}

/// A question of the putting.
struct Question {
    title: String,
    lines: Vec<String>,
    answers: Vec<SharedString>,
    /// One of these is chosen before the answer is given.
    choices: Vec<(String, String)>,
}

/// What one drop leads to.
#[derive(Default)]
struct Outcome {
    edits: Vec<Edit>,
    /// The titles of what the edits put in, and the kind of each.
    added: Vec<(String, Kind)>,
    worlds: Vec<(PathBuf, String)>,
    refused: Vec<Notice>,
    /// The user was told in this drop that their files are programs.
    told: bool,
}

/// What of one thing is not done, with its name in front.
fn refused(name: &str, notice: Notice) -> Notice {
    Notice::new(format!("{name}: {}", notice.what), notice.fix)
}

fn name_of(path: &std::path::Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

impl ContentPage {
    /// Puts in all of these, which were let go of or chosen together.
    pub(super) fn put_in(
        &mut self,
        sources: Vec<Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if sources.is_empty() {
            return;
        }
        if self.busy.contains_key(&server) || self.putting.is_some() {
            toast("바꾸는 중입니다").show(window, cx);
            return;
        }
        let cancel = CancellationToken::new();
        self.puts += 1;
        let number = self.puts;
        self.busy.insert(server.clone(), Vec::new());
        self.putting = Some(Putting {
            number,
            server: server.clone(),
            cancel: cancel.clone(),
            at: 0,
            of: sources.len(),
            asking: None,
        });
        let flow = Flow {
            page: cx.entity().downgrade(),
            backend: self.model.read(cx).backend().clone(),
            server,
            tab: self.tab(cx),
            number,
            cancel,
        };
        cx.spawn_in(window, async move |_, cx| flow.run(sources, cx).await)
            .detach();
        cx.notify();
    }

    /// Gives up what is being put in: nothing of it happens any more.
    pub(super) fn abandon_putting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(putting) = self.putting.take() else {
            return;
        };
        putting.cancel.cancel();
        if let Some(asking) = putting.asking {
            window.close_dialog_by_id(asking, cx);
        }
        self.busy.remove(&putting.server);
        cx.notify();
    }

    /// The window for the user's own files, or for a world.
    pub(super) fn open_put_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(server), Some(tab)) = (self.server.clone(), self.tab(cx)) else {
            return;
        };
        let title = match tab {
            Tab::Worlds => "월드 넣기".to_string(),
            tab => format!("{} 파일 넣기", text::tab_name(tab)),
        };
        let page = cx.entity().downgrade();
        let backend = self.model.read(cx).backend().clone();
        let id = Rc::new(Cell::new(None));
        let dialog_id = id.clone();
        let view =
            cx.new(|cx| PutWindow::new(page, backend, server, tab, dialog_id.clone(), window, cx));
        let body = view.clone();
        let closed = view.downgrade();
        let opened = dialog(title)
            .body(move |_, _| body.clone())
            .cancel_label("닫기")
            .on_cancel(move |_, cx| {
                let _ = closed.update(cx, |view, _| view.receiving = None);
            })
            .open(window, cx);
        id.set(Some(opened));
        self.put_window = Some((opened, view.downgrade()));
    }

    /// Closes the window for own files, if it is open: it is of the server and
    /// tab that were shown.
    pub(super) fn close_put_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, view)) = self.put_window.take()
            && let Some(view) = view.upgrade()
        {
            view.update(cx, |view, _| view.receiving = None);
            window.close_dialog_by_id(id, cx);
        }
    }
}

struct Flow {
    page: WeakEntity<ContentPage>,
    backend: Rc<dyn Backend>,
    server: String,
    tab: Option<Tab>,
    number: u64,
    cancel: CancellationToken,
}

impl Flow {
    async fn run(self, sources: Vec<Source>, cx: &mut AsyncWindowContext) {
        let mut made = Outcome::default();
        for (at, source) in sources.into_iter().enumerate() {
            self.page_do(cx, |page, _, cx| {
                if let Some(putting) = &mut page.putting {
                    putting.at = at;
                    cx.notify();
                }
            });
            if self.take(source, &mut made, cx).await.is_err() || !self.still(cx) {
                // What is still busy is let go of here if the page was left
                // only for another tab.
                self.page_do(cx, |page, window, cx| {
                    if page.putting.as_ref().map(|putting| putting.number) == Some(self.number) {
                        page.abandon_putting(window, cx);
                    }
                });
                return;
            }
        }
        self.page_do(cx, |page, window, cx| page.finish(made, window, cx));
    }

    /// Looks at one source and notes in `made` what becomes of it.
    async fn take(
        &self,
        source: Source,
        made: &mut Outcome,
        cx: &mut AsyncWindowContext,
    ) -> Result<(), Gone> {
        let found = match source {
            Source::Looked(looked) => Found::Content(looked),
            Source::Path(path) => self.find(path).await,
        };
        if !self.still(cx) {
            return Err(Gone);
        }
        match found {
            Found::Given(gone) => Err(gone),
            Found::Refused(notice) => {
                made.refused.push(notice);
                Ok(())
            }
            Found::Worlds(path, worlds) => self.take_world(path, worlds, made, cx).await,
            Found::Content(looked) => self.take_content(*looked, made, cx).await,
        }
    }

    /// What is at `path`: worlds, something to put into a folder of contents,
    /// or neither.
    async fn find(&self, path: PathBuf) -> Found {
        let name = name_of(&path);
        let folder = self.backend.is_folder(path.clone()).await;
        let mut no_world = None;
        if folder || name.to_lowercase().ends_with(".zip") {
            match self.backend.worlds_in(path.clone()).await {
                Ok(worlds) if !worlds.is_empty() => return Found::Worlds(path, worlds),
                Ok(_) => {}
                Err(error) => no_world = Some(error),
            }
        }
        if self.cancel.is_cancelled() {
            return Found::Given(Gone);
        }
        let own = match folder {
            true => Own::Folder(path),
            false => Own::File(path),
        };
        let looked = self
            .backend
            .look_at(&self.server, own, Arc::new(|_, _| {}), self.cancel.clone())
            .await;
        let error = match (looked, no_world) {
            // A zip that is refused as a world is one only as a data pack.
            (Ok(looked), Some(error)) if !looked.kinds.contains(&Kind::DataPack) => error,
            (Ok(looked), _) => return Found::Content(Box::new(looked)),
            (Err(Error::Cancelled), _) => return Found::Given(Gone),
            (Err(error), no_world) => no_world.unwrap_or(error),
        };
        tracing::info!(kind = kind_of(&error), "cannot put a file in");
        Found::Refused(refused(&name, explain(&error)))
    }

    async fn take_world(
        &self,
        path: PathBuf,
        worlds: Vec<FoundWorld>,
        made: &mut Outcome,
        cx: &mut AsyncWindowContext,
    ) -> Result<(), Gone> {
        let at = match worlds.len() {
            1 => 0,
            _ => {
                let choices = worlds
                    .iter()
                    .map(|world| (world.name.clone(), format_file_size(world.size)))
                    .collect();
                let question = Question {
                    title: "어느 월드를 넣을까요?".to_string(),
                    lines: vec![name_of(&path)],
                    answers: vec!["넣기".into()],
                    choices,
                };
                match self.ask(question, cx).await {
                    Some((_, chosen)) => chosen,
                    None => return Ok(()),
                }
            }
        };
        if let Some(world) = worlds.into_iter().nth(at) {
            made.worlds.push((path, world.at));
        }
        Ok(())
    }

    async fn take_content(
        &self,
        looked: Looked,
        made: &mut Outcome,
        cx: &mut AsyncWindowContext,
    ) -> Result<(), Gone> {
        let Some((has_tab, there)) = self.page_read(cx, |page, cx| {
            let has_tab: Vec<Kind> = page.kinds(cx);
            // What was found on the disk counts, also where the list of the
            // page does not have it yet.
            let there = looked.has.clone().map(|at| {
                let listed = page.lists.iter().find_map(|(kind, list)| {
                    let item = list.iter().find(|item| item.at == at)?;
                    Some((*kind, item.name.clone()))
                });
                let (kind, name) = match listed {
                    Some((kind, name)) => (Some(kind), name),
                    None => (None, looked.title.clone()),
                };
                There { at, kind, name }
            });
            (has_tab, there)
        }) else {
            return Err(Gone);
        };
        // The kinds it can be here: what it says it is, or what its ending
        // allows where it says nothing.
        let jar = looked.name.to_lowercase().ends_with(".jar");
        let allowed: &[Kind] = match jar {
            true => &[Kind::Mod, Kind::Plugin],
            false => &[Kind::DataPack],
        };
        let untold = looked.kinds.is_empty();
        let candidates: Vec<Kind> = match untold {
            true => allowed.to_vec(),
            false => looked.kinds.clone(),
        };
        let candidates: Vec<Kind> = candidates
            .into_iter()
            .filter(|kind| has_tab.contains(kind))
            .collect();
        if candidates.is_empty() || (untold && !looked.fits) {
            let notice = Notice::new(UNFIT, "서버의 종류와 버전에 맞는 것을 고르세요.");
            made.refused.push(refused(&looked.title, notice));
            return Ok(());
        }
        let mut lines = Vec::new();
        if !looked.fits {
            lines.push(MAY_NOT_RUN.to_string());
        }
        let warns =
            looked.known.is_none() && !made.told && self.backend.must_warn(&self.server).await;
        if warns {
            lines.push(PROGRAM.to_string());
        }
        if !self.still(cx) {
            return Err(Gone);
        }
        let listed = there.as_ref().and_then(|there| there.kind);
        let listed = listed.filter(|kind| candidates.contains(kind));
        let asks_where = listed.is_none() && untold;
        let kind = match listed {
            Some(kind) => kind,
            None if !untold => candidates[0],
            None => {
                let name = std::iter::once(looked.name.clone());
                let question = Question {
                    title: "어디에 넣을까요?".to_string(),
                    lines: name.chain(lines.clone()).collect(),
                    answers: candidates
                        .iter()
                        .map(|kind| format!("{}에 넣기", text::kind_name(*kind)).into())
                        .collect(),
                    choices: Vec::new(),
                };
                match self.ask(question, cx).await {
                    Some((answer, _)) => candidates[answer],
                    None => return Ok(()),
                }
            }
        };
        // Asked where it goes, it was told all of this there.
        if asks_where {
            lines.clear();
        }
        if there.is_some() || !lines.is_empty() {
            let (title, yes) = match &there {
                Some(There { name, .. }) => (format!("{name}{} 바꿀까요?", object(name)), "바꾸기"),
                None => (
                    format!("{}{} 넣을까요?", looked.title, object(&looked.title)),
                    "넣기",
                ),
            };
            let question = Question {
                title,
                lines,
                answers: vec![yes.into()],
                choices: Vec::new(),
            };
            if self.ask(question, cx).await.is_none() {
                return Ok(());
            }
        }
        if warns {
            made.told = true;
            self.backend.warned(&self.server).await;
        }
        made.added.push((looked.title, kind));
        made.edits.push(Edit::PutFile {
            from: looked.from,
            name: looked.name,
            kind,
            page: looked.page,
            over: there.map(|there| there.at),
        });
        Ok(())
    }

    /// The number of the answer given and of the choice, or `None` if the
    /// question was closed without one.
    async fn ask(&self, question: Question, cx: &mut AsyncWindowContext) -> Option<(usize, usize)> {
        let (tell, told) = oneshot::channel::<Option<(usize, usize)>>();
        let tell = Rc::new(RefCell::new(Some(tell)));
        let number = self.number;
        self.page
            .update_in(cx, |page, window, cx| {
                if page.putting.as_ref().map(|putting| putting.number) != Some(number) {
                    return;
                }
                let id = open_question(question, tell, window, cx);
                if let Some(putting) = &mut page.putting {
                    putting.asking = Some(id);
                }
            })
            .ok()?;
        told.await.ok().flatten()
    }

    /// Whether the page still shows what this putting began on.
    fn still(&self, cx: &mut AsyncWindowContext) -> bool {
        let (number, server, tab) = (self.number, &self.server, self.tab);
        self.page_read(cx, |page, cx| {
            page.putting.as_ref().map(|putting| putting.number) == Some(number)
                && page.server.as_ref() == Some(server)
                && page.shown
                && page.tab(cx) == tab
        })
        .unwrap_or(false)
    }

    fn page_read<R>(
        &self,
        cx: &mut AsyncWindowContext,
        read: impl FnOnce(&ContentPage, &Context<ContentPage>) -> R,
    ) -> Option<R> {
        self.page.update(cx, |page, cx| read(page, cx)).ok()
    }

    fn page_do(
        &self,
        cx: &mut AsyncWindowContext,
        work: impl FnOnce(&mut ContentPage, &mut Window, &mut Context<ContentPage>),
    ) {
        let _ = self.page.update_in(cx, work);
    }
}

fn open_question(
    question: Question,
    tell: Rc<RefCell<Option<Answer>>>,
    window: &mut Window,
    cx: &mut Context<ContentPage>,
) -> DialogId {
    let Question {
        title,
        lines,
        answers,
        choices,
    } = question;
    let chosen = cx.new(|_| 0usize);
    let body_chosen = chosen.clone();
    let mut shown = dialog(title).body(move |_, cx| {
        let selected = *body_chosen.read(cx);
        let chosen = body_chosen.clone();
        let rows: Vec<(&str, &str)> = choices
            .iter()
            .map(|(name, note)| (name.as_str(), note.as_str()))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .children(lines.iter().enumerate().map(|(ix, text)| {
                div()
                    .text_color(color::DIM)
                    .child(line(("put-line", ix), text.clone()))
            }))
            .when(!rows.is_empty(), |this| {
                this.child(
                    radio_rows("put-choices", &rows, selected)
                        .name("월드")
                        .on_select(move |ix, window, cx| {
                            chosen.update(cx, |chosen, cx| {
                                *chosen = ix;
                                cx.notify();
                            });
                            window.refresh();
                        }),
                )
            })
    });
    for (number, label) in answers.into_iter().enumerate() {
        let (tell, chosen) = (tell.clone(), chosen.clone());
        let looks = match number {
            0 => BtnStyle::Primary,
            _ => BtnStyle::Secondary,
        };
        shown = shown.careful_action(label, looks, move |_, cx| {
            if let Some(tell) = tell.borrow_mut().take() {
                let _ = tell.send(Some((number, *chosen.read(cx))));
            }
            true
        });
    }
    shown
        .on_cancel(move |_, _| {
            if let Some(tell) = tell.borrow_mut().take() {
                let _ = tell.send(None);
            }
        })
        .open(window, cx)
}

impl ContentPage {
    /// What a drop came to: one change of the contents, then the worlds.
    fn finish(&mut self, made: Outcome, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.putting = None;
        self.busy.remove(&server);
        let Outcome {
            edits,
            added,
            worlds,
            refused,
            ..
        } = made;
        if !refused.is_empty() {
            self.model.update(cx, |model, cx| {
                model.fail("넣지 못했습니다", refused, cx);
            });
        }
        if !edits.is_empty() {
            // To the tab of what goes in, unless some of it goes into this one.
            let here = self.kind(cx);
            let there = added.iter().map(|(_, kind)| *kind);
            if !there.clone().any(|kind| Some(kind) == here)
                && let Some(kind) = there.into_iter().next()
            {
                self.choose_tab(text::tab_of(kind), window, cx);
            }
            let titles = added.into_iter().map(|(title, _)| title).collect();
            self.change(edits, Said::Added(titles), window, cx);
        } else if !worlds.is_empty() {
            self.choose_tab(Tab::Worlds, window, cx);
        }
        if !worlds.is_empty() {
            self.put_worlds(server, worlds, window, cx);
        }
        cx.notify();
    }

    fn put_worlds(
        &mut self,
        server: String,
        worlds: Vec<(PathBuf, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let put = self
            .model
            .update(cx, |model, cx| model.put_worlds(&server, worlds, cx));
        cx.spawn_in(window, async move |page, cx| {
            let names = put.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_ref() != Some(&server) || !page.shown || names.is_empty() {
                    return;
                }
                toast(text::worlds_put(&names)).show(window, cx);
            });
        })
        .detach();
    }
}

/// The window for own files: where to let them go, the button that picks them,
/// and the address to download one from.
pub(super) struct PutWindow {
    page: WeakEntity<ContentPage>,
    backend: Rc<dyn Backend>,
    server: String,
    tab: Tab,
    address: Entity<InputState>,
    receiving: Option<Receiving>,
    failed: Option<Notice>,
    dialog: Rc<Cell<Option<DialogId>>>,
    /// The number of the latest download.
    asked: u64,
    _typed: Subscription,
}

/// A download under way. It is given up when this is dropped.
struct Receiving {
    cancel: CancellationToken,
    done: u64,
    total: Option<u64>,
}

impl Drop for Receiving {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Whether it looks like an address that can be downloaded from: only `https`,
/// with a host that has a dot in it. The core has the last word.
fn is_address(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.split_once('.')
        .is_some_and(|(before, after)| !before.is_empty() && !after.is_empty())
}

impl PutWindow {
    #[allow(clippy::too_many_arguments)]
    fn new(
        page: WeakEntity<ContentPage>,
        backend: Rc<dyn Backend>,
        server: String,
        tab: Tab,
        dialog: Rc<Cell<Option<DialogId>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("https://"));
        let typed = cx.subscribe_in(&address, window, |this, _, event, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => this.receive(window, cx),
            _ => {}
        });
        PutWindow {
            page,
            backend,
            server,
            tab,
            address,
            receiving: None,
            failed: None,
            dialog,
            asked: 0,
            _typed: typed,
        }
    }

    fn address(&self, cx: &gpui_kit::App) -> Option<String> {
        let typed = self.address.read(cx).value().trim().to_string();
        is_address(&typed).then_some(typed)
    }

    /// Downloads what is at the address that was typed.
    fn receive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(address) = self.address(cx) else {
            return;
        };
        if self.receiving.is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        self.receiving = Some(Receiving {
            cancel: cancel.clone(),
            done: 0,
            total: None,
        });
        self.failed = None;
        self.asked += 1;
        let asked = self.asked;
        let (tell, mut told) = watch::channel((0, None));
        let on = Arc::new(move |done, total| {
            let _ = tell.send((done, total));
        });
        let looked = self
            .backend
            .look_at(&self.server, Own::Url(address), on, cancel);
        cx.spawn(async move |this, cx| {
            while told.changed().await.is_ok() {
                let (done, total) = *told.borrow_and_update();
                let shown = this.update(cx, |this, cx| {
                    if this.asked == asked
                        && let Some(receiving) = &mut this.receiving
                    {
                        (receiving.done, receiving.total) = (done, total);
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let looked = looked.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Given up, or asked anew.
                if this.asked != asked || this.receiving.is_none() {
                    return;
                }
                this.receiving = None;
                match looked {
                    Ok(looked) => {
                        this.hand_over(vec![Source::Looked(Box::new(looked))], window, cx)
                    }
                    Err(error) => {
                        tracing::info!(kind = kind_of(&error), "cannot download a file");
                        this.failed = Some(explain(&error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Closes the window and has the page put these in.
    fn hand_over(&mut self, sources: Vec<Source>, window: &mut Window, cx: &mut Context<Self>) {
        if sources.is_empty() {
            return;
        }
        self.receiving = None;
        if let Some(id) = self.dialog.get() {
            window.close_dialog_by_id(id, cx);
        }
        let (page, server) = (self.page.clone(), self.server.clone());
        window.defer(cx, move |window, cx| {
            let _ = page.update(cx, |page, cx| {
                page.put_window = None;
                // Never into another server than the window was opened for.
                if page.server.as_ref() == Some(&server) && page.shown {
                    page.put_in(sources, window, cx);
                }
            });
        });
    }

    fn pick(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some("넣기".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Ok(Ok(Some(paths))) = chosen {
                    let sources = paths.into_iter().map(Source::Path).collect();
                    this.hand_over(sources, window, cx);
                }
            });
        })
        .detach();
    }

    fn zone(&self, cx: &mut Context<Self>) -> AnyElement {
        let worlds = self.tab == Tab::Worlds;
        let words = match worlds {
            true => "월드 폴더나 zip 파일을 여기에 놓으세요",
            false => "파일을 여기에 놓으세요",
        };
        // A world can be a folder, and so can a data pack.
        let folders = matches!(self.tab, Tab::Worlds | Tab::DataPacks);
        let busy = self.receiving.is_some();
        div()
            .id("put-zone")
            .test_support()
            .flex()
            .flex_col()
            .items_center()
            .gap(size::PUT_GAP)
            .py(size::PUT_PAD_Y)
            .px(size::PUT_PAD_X)
            .rounded(radius::CARD)
            .bg(color::MAIN)
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAISED))
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                if this.receiving.is_none() {
                    let sources = dropped.paths().iter().cloned().map(Source::Path).collect();
                    this.hand_over(sources, window, cx);
                }
            }))
            .child(div().text(style::LABEL).child(line("put-words", words)))
            .child(
                div()
                    .flex()
                    .gap(size::CONTROL_GAP)
                    .child(
                        button("put-files", "파일 고르기", BtnStyle::Secondary)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick(false, window, cx);
                            })),
                    )
                    .when(folders, |this| {
                        this.child(
                            button("put-folders", "폴더 고르기", BtnStyle::Secondary)
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick(true, window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn address_line(&self, cx: &mut Context<Self>) -> AnyElement {
        const LABEL: &str = "다운로드 주소로 넣기";
        let action = match &self.receiving {
            Some(_) => button("put-stop", "취소", BtnStyle::Secondary)
                .name("받기 취소")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.receiving = None;
                    cx.notify();
                })),
            None => button("put-receive", "받기", BtnStyle::Secondary)
                .disabled(self.address(cx).is_none())
                .on_click(cx.listener(|this, _, window, cx| this.receive(window, cx))),
        };
        let receiving = self
            .receiving
            .as_ref()
            .map(|receiving| match receiving.total {
                Some(total) if total > 0 => {
                    let done = format_file_size(receiving.done);
                    format!("받는 중, {done} / {}", format_file_size(total))
                }
                _ => "받는 중".to_string(),
            });
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mt(size::PUT_LABEL_ABOVE)
                    .mb(size::PUT_LABEL_BELOW)
                    .text(style::LABEL)
                    .child(LABEL),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(size::CONTROL_GAP)
                    .child(div().flex_1().min_w_0().child(text_input(
                        &self.address,
                        LABEL,
                        Surface::Card,
                    )))
                    .child(action),
            )
            .children(receiving.map(|words| {
                div()
                    .mt(size::PUT_LABEL_BELOW)
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(line("put-receiving", words))
            }))
            .children(self.failed.as_ref().map(|notice| {
                div()
                    .id("put-failed")
                    .test_support()
                    .role(Role::Group)
                    .mt(size::PUT_LABEL_BELOW)
                    .text_color(color::FAIL)
                    .child(line("put-failed-what", notice.what.clone()))
                    .child(line("put-failed-fix", notice.fix.clone()))
            }))
            .into_any_element()
    }
}

impl Render for PutWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(self.zone(cx))
            .when(self.tab != Tab::Worlds, |this| {
                this.child(self.address_line(cx))
            })
    }
}
