//! The changes of the page. Each is saved as it is made, and what was done with
//! a file can be taken back from the notice that tells it.

use std::path::PathBuf;

use gpui_kit::{AsyncWindowContext, Context, WeakEntity, Window};
use mcsm_core::{Result, friends::AskFirst, run::RunState};
use mcsm_link::Place;
use mcsm_ui::toast;

use super::FriendsPage;
use crate::{
    app::friends::Press,
    backend::Fut,
    link::chosen::Put,
    messages::{explain, kind_of},
    pages::{
        content::{added, ask_if_it_goes_in, changed},
        object,
    },
};

/// What takes a change back, on the page that made it.
pub(super) type Back = Box<dyn Fn(&mut FriendsPage, &mut Window, &mut Context<FriendsPage>)>;

impl FriendsPage {
    /// Waits for a change, tells what did not work under `failed`, gives what
    /// came of it to `then` while its server is still the one on the screen, and
    /// reads anew.
    pub(super) fn change<T: 'static>(
        &mut self,
        failed: &'static str,
        made: Fut<Result<T>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let server = self.server.clone();
        cx.spawn_in(window, async move |page, cx| {
            let made = made.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server != server {
                    return;
                }
                match made {
                    Ok(made) => then(page, made, window, cx),
                    Err(error) => page.failed(failed, &error, cx),
                }
                page.load(window, cx);
            });
        })
        .detach();
    }

    pub(super) fn failed(
        &mut self,
        failed: &'static str,
        error: &mcsm_core::Error,
        cx: &mut Context<Self>,
    ) {
        tracing::warn!(kind = kind_of(error), "cannot change what friends get");
        let notice = explain(error);
        self.model
            .update(cx, |model, cx| model.fail(failed, vec![notice], cx));
    }

    /// Says what was done, with the way back where there is one.
    pub(super) fn say(
        &mut self,
        words: impl Into<gpui_kit::SharedString>,
        back: Option<Back>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let mut shown = toast(words.into());
        if let Some(back) = back {
            let page = cx.entity().downgrade();
            shown = shown.action("되돌리기", move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.toast = None;
                    back(page, window, cx);
                });
            });
        }
        let number = shown.show_numbered(window, cx);
        self.toast = number.map(|id| (server, id));
    }

    pub(super) fn show_to_friends(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        // Shown at once, and read anew once it is written.
        if let Some(Ok(choices)) = &mut self.choices {
            choices.shown = on;
        }
        self.model.update(cx, |model, cx| {
            model.press_switch(&server, Press::Shown(on), cx)
        });
        cx.notify();
    }

    pub(super) fn set_must(
        &mut self,
        place: Place,
        name: String,
        must: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if let Some(Ok(choices)) = &mut self.choices {
            let own = choices.own.iter_mut();
            if let Some(one) = own
                .into_iter()
                .find(|one| one.place == place && one.name == name)
            {
                one.must = must;
            }
        }
        let press = Press::Must { place, name, must };
        self.model
            .update(cx, |model, cx| model.press_switch(&server, press, cx));
        cx.notify();
    }

    /// Takes a file out of what is for friends only.
    pub(super) fn remove(
        &mut self,
        place: Place,
        name: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let backend = self.model.read(cx).backend().clone();
        let made = backend.take_from_friends(&server, place, name);
        self.change(
            "빼지 못했습니다",
            made,
            window,
            cx,
            move |page, gone, window, cx| {
                let words = format!("{title}{} 뺐습니다", object(&title));
                let server = server.clone();
                let back: Back = Box::new(move |page, window, cx| {
                    let backend = page.model.read(cx).backend().clone();
                    let made = backend.give_back_to_friends(&server, gone.clone());
                    page.change("되돌리지 못했습니다", made, window, cx, |_, (), _, _| {});
                });
                page.say(words, Some(back), window, cx);
            },
        );
    }

    /// Says what was put in, with the way back. `downloaded` are those of the
    /// files that were got by hand, which the way back offers again.
    pub(super) fn say_put(
        &mut self,
        puts: Vec<Put>,
        downloaded: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if puts.is_empty() {
            return;
        }
        let words = put_words(&puts, false);
        self.say(
            words,
            Some(Self::unput(server, puts, downloaded)),
            window,
            cx,
        );
    }

    /// Takes back what was put in.
    pub(super) fn unput(server: String, puts: Vec<Put>, downloaded: Vec<PathBuf>) -> Back {
        Box::new(move |page, window, cx| {
            let backend = page.model.read(cx).backend().clone();
            let made = backend.unput_for_friends(&server, puts.clone());
            let downloaded = downloaded.clone();
            page.change(
                "되돌리지 못했습니다",
                made,
                window,
                cx,
                move |page, (), _, cx| page.give_back_to_web(&downloaded, cx),
            );
        })
    }

    /// Puts files of the host's own into the tab that is shown, one after the
    /// other. Those that cannot be put in are told of together.
    pub(super) fn put_files(
        &mut self,
        files: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.put_these(files, false, window, cx);
    }

    /// The same for a file that was got by hand from CurseForge: it is not
    /// offered again once it is in, and no other is asked for while it goes.
    pub(super) fn put_downloaded(
        &mut self,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.finding.as_ref().is_none_or(|finding| finding.putting) {
            return;
        }
        if self.put_these(vec![file], true, window, cx)
            && let Some(finding) = &mut self.finding
        {
            finding.putting = true;
            cx.notify();
        }
    }

    /// Puts them in, asking before one that is told not to be for friends or that
    /// takes the place of another.
    /// False if nothing was begun.
    fn put_these(
        &mut self,
        files: Vec<PathBuf>,
        downloaded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(server), Some(place)) = (self.server.clone(), self.tab().place()) else {
            return false;
        };
        if files.is_empty() {
            return false;
        }
        if self.putting {
            self.say("바꾸는 중입니다", None, window, cx);
            return false;
        }
        self.putting = true;
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            let (mut puts, mut failed) = (Vec::new(), Vec::new());
            let mut put_in = Vec::new();
            for file in files {
                // One after the other: one may take the place of the one before.
                let looked = backend.asks_for_friends(&server, place, file.clone());
                match looked.await {
                    Ok(Some(asks)) => {
                        if !Self::may_go_in(&page, &server, place, asks, cx).await {
                            continue;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        failed.push(error);
                        continue;
                    }
                }
                match backend.put_for_friends(&server, place, file.clone()).await {
                    Ok(put) => {
                        puts.push(put);
                        put_in.extend(downloaded.then_some(file));
                    }
                    Err(error) => failed.push(error),
                }
            }
            let _ = page.update_in(cx, |page, window, cx| {
                page.putting = false;
                if page.server.as_ref() != Some(&server) {
                    return;
                }
                if let Some(finding) = page.finding.as_mut().filter(|_| downloaded) {
                    finding.putting = false;
                    cx.notify();
                }
                page.put_from_web(&put_in, cx);
                if !put_in.is_empty() {
                    page.focus_web(window, cx);
                }
                page.say_put(puts, put_in, window, cx);
                if !failed.is_empty() {
                    let notices = failed.iter().map(|error| {
                        tracing::warn!(kind = kind_of(error), "cannot put a file in");
                        explain(error)
                    });
                    let notices = notices.collect();
                    page.model.update(cx, |model, cx| {
                        model.fail("넣지 못했습니다", notices, cx);
                    });
                }
                page.load(window, cx);
            });
        })
        .detach();
        true
    }

    /// Asks whether a file goes in that may not run or takes the place of another,
    /// while the page still shows what it was chosen for.
    async fn may_go_in(
        page: &WeakEntity<Self>,
        server: &str,
        place: Place,
        asks: AskFirst,
        cx: &mut AsyncWindowContext,
    ) -> bool {
        let names: Vec<&str> = asks.replaces.iter().map(|one| &*one.title).collect();
        let replaces = (!names.is_empty()).then(|| names.join(", "));
        // No shader is ever required.
        let stays = (replaces.is_some() && place != Place::Shader).then(|| {
            match asks.replaces.iter().any(|one| one.must) {
                true => "계속 필수입니다.",
                false => "계속 필수가 아닙니다.",
            }
        });
        let shows = |page: &Self| {
            page.shown
                && page.server.as_deref() == Some(server)
                && page.tab().place() == Some(place)
        };
        let told = page.update_in(cx, |page, window, cx| {
            shows(page).then(|| {
                let (id, told) = ask_if_it_goes_in(
                    &asks.title,
                    asks.unfit,
                    replaces.as_deref(),
                    stays,
                    window,
                    cx,
                );
                page.question = Some(id);
                told
            })
        });
        let Ok(Some(told)) = told else {
            return false;
        };
        let yes = told.await.ok().flatten().is_some();
        let still = page.update(cx, |page, _| {
            page.question = None;
            shows(page)
        });
        yes && still.unwrap_or(false)
    }

    /// Lets those in whose address is not the one their account signed in from.
    pub(super) fn allow_proxies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let backend = self.model.read(cx).backend().clone();
        let made = backend.allow_proxies(&server);
        self.change(
            "바꾸지 못했습니다",
            made,
            window,
            cx,
            move |page, (), window, cx| {
                let state = page.model.read(cx).status_of(&server);
                let running = matches!(
                    state,
                    Some(RunState::Starting { .. } | RunState::Running { .. })
                );
                if running {
                    page.say("다시 시작하면 적용됩니다", None, window, cx);
                }
            },
        );
    }
}

/// The notice of what was put in, which says where it took the place of what was
/// there. Of what was found, those after the first had to come with it.
pub(super) fn put_words(puts: &[Put], found: bool) -> String {
    let names: Vec<String> = puts.iter().map(|put| put.added.title.clone()).collect();
    let replaced = |put: &Put| !put.replaced.is_empty();
    match puts {
        [put] if replaced(put) => {
            let title = &put.added.title;
            match &put.added.number {
                Some(number) => changed(title, number),
                None => format!("{title}{} 바꿨습니다", object(title)),
            }
        }
        _ if found => added(&names[..1], &names[1..]),
        _ if puts.iter().all(replaced) => format!("{}개를 바꿨습니다", puts.len()),
        _ => added(&names, &[]),
    }
}
