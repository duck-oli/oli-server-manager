//! What becomes of what the user puts in by hand, chosen in the window for it
//! or let go of on the page. Each file, folder or zip is looked
//! at, what is to be asked about it is asked, one question at a time, and then
//! all mods, plugins and data packs go in as one change. Worlds are copied in
//! one after another. Nothing is put in once the page shows something else.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    App, AppContext as _, AsyncWindowContext, Context, ParentElement as _, SharedString,
    Styled as _, WeakEntity, Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    Error,
    content::{Edit, ItemId, Kind, Looked, Own, Seen, Tab, worlds::FoundWorld},
};
use mcsm_ui::{
    BtnStyle,
    bar::format_file_size,
    dialog, radio_rows, toast,
    tokens::{color, size},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{ContentPage, Said, text};
use crate::{
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::object,
    shell::line,
};

const PROGRAM: &str = "서버에서 실행되는 프로그램입니다. 믿을 수 있는 것만 넣으세요.";
const MAY_NOT_RUN: &str = "이 서버에서 켜지지 않을 수 있습니다.";
const UNFIT: &str = "이 서버에 맞지 않습니다.";

/// Asks, in the words and the window of this page, whether a file goes in that
/// may not run or takes the place of what is called `replaces`, of which `stays`
/// is said. An answer comes only if it is yes or the question is closed; the id
/// closes the window.
pub(crate) fn ask_if_it_goes_in(
    title: &str,
    may_not_run: bool,
    replaces: Option<&str>,
    stays: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> (DialogId, oneshot::Receiver<Option<(usize, usize)>>) {
    let (tell, told) = oneshot::channel();
    let (title, yes) = put_or_change(title, replaces);
    let warned = may_not_run.then_some(MAY_NOT_RUN);
    let question = Question {
        title,
        lines: warned
            .into_iter()
            .chain(stays)
            .map(str::to_string)
            .collect(),
        answers: vec![yes.into()],
        choices: Vec::new(),
    };
    let tell = Rc::new(RefCell::new(Some(tell)));
    (open_question(question, tell, window, cx), told)
}

/// The question of whether the one of this title goes in, or takes the place of
/// what is called `replaces`, and the word for yes.
fn put_or_change(title: &str, replaces: Option<&str>) -> (String, &'static str) {
    match replaces {
        Some(name) => (format!("{name}{} 바꿀까요?", object(name)), "바꾸기"),
        None => (format!("{title}{} 넣을까요?", object(title)), "넣기"),
    }
}

/// One thing that is to be put in.
pub(super) enum Source {
    /// A file, folder or zip of this PC.
    Path(PathBuf),
    /// What was downloaded, and looked at already.
    Looked(Box<Looked>),
    /// What was downloaded, to be looked at anew.
    Downloaded { file: PathBuf, name: String },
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
    /// What each of them was found to be.
    looked: Vec<Looked>,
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
    pub(super) fn put_own(
        &mut self,
        sources: Vec<Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.put_these(sources, false, window, cx);
    }

    /// The same. With `again` they are looked at once more, as one of the
    /// files was another by the time it was put in: not a third time.
    pub(super) fn put_these(
        &mut self,
        sources: Vec<Source>,
        again: bool,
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
            again,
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
}

struct Flow {
    page: WeakEntity<ContentPage>,
    backend: Rc<dyn Backend>,
    server: String,
    tab: Option<Tab>,
    number: u64,
    cancel: CancellationToken,
    again: bool,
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
        let again = self.again;
        self.page_do(cx, |page, window, cx| page.finish(made, again, window, cx));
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
            Source::Downloaded { file, name } => {
                let own = Own::Downloaded {
                    file,
                    name: name.clone(),
                };
                self.look(own, name, None).await
            }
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
        // A folder is a world or nothing that is taken: data packs go in as
        // zips.
        if folder {
            let error = no_world.unwrap_or(Error::NotContent);
            tracing::info!(kind = kind_of(&error), "cannot put a folder in");
            return Found::Refused(refused(&name, explain(&error)));
        }
        self.look(Own::File(path), name, no_world).await
    }

    /// What `own` is to be put into a folder of contents, `no_world` being why
    /// it is no world.
    async fn look(&self, own: Own, name: String, no_world: Option<Error>) -> Found {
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
                // Also what came with the modpack, which has a list of its own.
                let mut lists = page.lists.iter().chain(&page.pack.items);
                let listed = lists.find_map(|(kind, list)| {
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
        // One of the same mod that goes in with this choice already: only one
        // of the two does.
        let mut with = made.added.iter().zip(&made.looked);
        let earlier = with.position(|((_, of), one)| *of == kind && one.is_same_as(&looked, kind));
        // What this one would replace, by its name: that one, what the server
        // has, or what waits to be put in.
        let replaces = earlier
            .map(|at| made.added[at].0.clone())
            .or_else(|| there.as_ref().map(|there| there.name.clone()))
            .or_else(|| looked.coming.clone());
        if replaces.is_some() || !lines.is_empty() {
            let (title, yes) = put_or_change(&looked.title, replaces.as_deref());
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
        let mut over = there.map(|there| there.at);
        let mut over_was = over.as_ref().and(looked.has_sha512);
        if let Some(at) = earlier {
            made.added.remove(at);
            made.looked.remove(at);
            // What that one was to take the place of, this one takes.
            if let Edit::PutFile {
                over: had, seen, ..
            } = made.edits.remove(at)
                && over.is_none()
            {
                (over, over_was) = (had, seen.and_then(|seen| seen.over));
            }
        }
        let seen = looked.sha512.map(|sha512| {
            Box::new(Seen {
                sha512,
                over: over_was,
                version: looked.known.clone(),
            })
        });
        made.added.push((looked.title.clone(), kind));
        made.looked.push(looked.clone());
        made.edits.push(Edit::PutFile {
            from: looked.from,
            name: looked.name,
            kind,
            page: looked.page,
            curseforge: looked.curseforge,
            over,
            seen,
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
    cx: &mut App,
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
    fn finish(&mut self, made: Outcome, again: bool, window: &mut Window, cx: &mut Context<Self>) {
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
            let said = Said::Added {
                names: titles,
                along: Vec::new(),
                found: None,
            };
            self.looked_again = again;
            self.change(edits, said, window, cx);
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
