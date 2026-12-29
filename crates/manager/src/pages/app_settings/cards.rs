//! The lines of the app's settings about servers and backups: what counts for
//! every server, the limit of the backups of all of them, and the start of the
//! app with Windows.

use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, Focusable as _, ParentElement as _, Styled as _,
    Subscription, WeakEntity, Window,
    component::{WindowExt as _, dialog::DialogId, input::InputEvent},
    div,
};
use mcsm_core::{backup::Doomed, store::AppSettings};
use mcsm_ui::{
    BtnStyle, InputState, Surface, dialog, switch, text_input,
    tokens::{StyledText as _, color, size},
};

use super::{AppSettingsPage, setting_row};
use crate::{
    app::{AppModel, Part},
    messages::{explain, kind_of},
    pages::backup::{
        doomed::{DoomedView, SHRINK},
        text::format_backup_size,
    },
    shell::line,
};

const KEEP_AWAKE: &str = "서버가 켜져 있으면 절전 막기";
const REVIVE: &str = "비정상 종료되면 다시 켜기";
const WITH_WINDOWS: &str = "Windows를 켤 때 구동기도 켜기";
const LOOK: &str = "켤 때 접속 주소 확인";
const WITH_WINDOWS_NOTE: &str = "예약은 구동기가 켜져 있어야 동작합니다";

const LIMIT: &str = "모든 서버의 백업 용량 제한";
const LIMIT_GB: &str = "모든 서버의 백업 용량 제한, GB";
/// The most that can be chosen as the limit of all backups, and the first choice.
const MOST_GB: u32 = 100_000;
const FIRST_GB: u32 = 100;
const GIB: u64 = 1024 * 1024 * 1024;

/// Whether Windows starts the app, which is kept by Windows and not in the settings.
#[derive(Default)]
pub(super) struct WithWindows {
    /// `None` until it was read: the switch cannot be used until then.
    on: Option<bool>,
    /// It is being read, also again: it is not written meanwhile.
    reading: bool,
    /// It is being written, so it is not read meanwhile: the answer could be of before.
    setting: bool,
    /// Counts the reads: only the answer to the latest counts.
    asked: u64,
    /// That it cannot be read was said once.
    told: bool,
}

/// The limit of the backups of all servers, as it is being chosen.
pub(super) struct Limit {
    /// One that deletes something is not kept before the user has said so.
    wanted: Option<Wanted>,
    /// Counts the choices: only the answer to the latest counts.
    chosen: u64,
    input: Entity<InputState>,
    /// What the field was last given, so that what is being typed is left alone.
    filled: Option<Option<u32>>,
    _heard: Subscription,
}

/// A limit that is asked about.
struct Wanted {
    gb: u32,
    /// The question, while it is on the screen.
    question: Option<DialogId>,
    /// What the question says goes with it, and the view of that.
    shown: Vec<Doomed>,
    see: Entity<DoomedView>,
    /// What goes with it came while the user was elsewhere: the question waits
    /// for them. Whether something else goes than what they said yes to.
    away: Option<bool>,
}

/// What the backups of all servers take.
#[derive(Default)]
pub(super) struct Total {
    bytes: Option<u64>,
    /// Over the limit, with nothing more that can go.
    stuck: bool,
    /// Counts the looks: only the answer to the latest counts.
    looked: u64,
    /// The limit that was kept at the latest look.
    limit: Option<Option<u32>>,
}

fn is_over(bytes: u64, limit_gb: u32) -> bool {
    bytes > u64::from(limit_gb).saturating_mul(GIB)
}

impl Limit {
    /// The field of the limit, and the watch on what the backups take.
    pub(super) fn new(
        model: &Entity<AppModel>,
        window: &mut Window,
        cx: &mut Context<AppSettingsPage>,
    ) -> Limit {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .validate(|text, _| text.bytes().all(|byte| byte.is_ascii_digit()))
        });
        let heard = cx.subscribe_in(&input, window, |page, input, event, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => page.typed_limit(window, cx),
                // Also told when another program comes to the front: the field
                // is not left then, and half a number can be in it.
                InputEvent::Blur if !input.focus_handle(cx).is_focused(window) => {
                    page.typed_limit(window, cx);
                }
                _ => {}
            }
        });
        let mut changed = model.read(cx).backend().backups_changed();
        changed.borrow_and_update();
        cx.spawn(async move |page, cx| {
            while changed.changed().await.is_ok() {
                changed.borrow_and_update();
                let looked = page.update(cx, |page, cx| {
                    if page.front {
                        page.look_at_total(cx);
                    }
                });
                if looked.is_err() {
                    break;
                }
            }
        })
        .detach();
        Limit {
            wanted: None,
            chosen: 0,
            input,
            filled: None,
            _heard: heard,
        }
    }
}

impl AppSettingsPage {
    /// What the cards do when something of the model is different. `appeared`:
    /// the page has just come to the front.
    pub(super) fn sync_cards(
        &mut self,
        appeared: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let front = self.front;
        let model = self.model.read(cx);
        let demo = model.total_demo();
        let kept = model.settings().map(|settings| settings.backups_limit_gb);
        if appeared {
            self.look_with_windows(cx);
            self.total.limit = None;
        }
        // A question does not stay over another page.
        let asking = |wanted: &Wanted| wanted.question.is_some();
        if !front && self.limit.wanted.as_ref().is_some_and(asking) {
            self.drop_question(window, cx);
        }
        self.fill_limit(window, cx);
        self.resume_limit(window, cx);
        if front && kept.is_some() && self.total.limit != kept {
            self.look_at_total(cx);
        }
        if front && demo && kept.is_some() && !std::mem::replace(&mut self.demo_applied, true) {
            self.show_part(Part::Backup, cx);
            cx.defer_in(window, |page, window, cx| {
                page.choose_limit(Some(FIRST_GB), window, cx);
            });
        }
    }

    fn look_with_windows(&mut self, cx: &mut Context<Self>) {
        if self.with_windows.setting {
            return;
        }
        self.with_windows.reading = true;
        self.with_windows.asked += 1;
        let number = self.with_windows.asked;
        let on = self.model.read(cx).backend().starts_with_windows();
        cx.spawn(async move |page, cx| {
            let on = on.await;
            let _ = page.update(cx, |page, cx| {
                if page.with_windows.asked != number {
                    return;
                }
                page.with_windows.reading = false;
                match on {
                    Ok(on) => page.with_windows.on = Some(on),
                    Err(error) => {
                        tracing::warn!(
                            kind = kind_of(&error),
                            "cannot read the start with Windows"
                        );
                        page.with_windows.on = None;
                        if !std::mem::replace(&mut page.with_windows.told, true) {
                            page.model.update(cx, |model, cx| {
                                model.fail("설정을 읽지 못했습니다", vec![explain(&error)], cx);
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows the switch as asked for at once, and puts it back if Windows refuses.
    fn start_with_windows(&mut self, on: bool, cx: &mut Context<Self>) {
        let state = &mut self.with_windows;
        if state.reading || state.setting || state.on.is_none() {
            return;
        }
        let before = state.on.replace(on);
        state.setting = true;
        let model = self.model.clone();
        let set = model.read(cx).backend().set_starts_with_windows(on);
        cx.spawn(async move |page, cx| {
            let set = set.await;
            let _ = page.update(cx, |page, cx| {
                page.with_windows.setting = false;
                if set.is_err() {
                    page.with_windows.on = before;
                }
                cx.notify();
            });
            // Told also if the window has closed meanwhile.
            if let Err(error) = set {
                tracing::warn!(kind = kind_of(&error), "cannot set the start with Windows");
                cx.update(|cx| {
                    model.update(cx, |model, cx| {
                        model.fail("설정을 저장하지 못했습니다", vec![explain(&error)], cx);
                    });
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// The limit as the switch and the field show it.
    fn shown_limit(&self, cx: &App) -> Option<u32> {
        match &self.limit.wanted {
            Some(wanted) => Some(wanted.gb),
            None => self.model.read(cx).settings()?.backups_limit_gb,
        }
    }

    fn fill_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_limit(cx);
        if self.limit.filled == Some(shown) {
            return;
        }
        self.limit.filled = Some(shown);
        let text = shown.map(|gb| gb.to_string()).unwrap_or_default();
        self.limit
            .input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    /// Takes what is in the field, if it is a limit. If not, the field goes back.
    fn typed_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Switched off meanwhile: what is left in the field turns nothing on.
        if self.shown_limit(cx).is_none() {
            return;
        }
        let typed = self.limit.input.read(cx).value().trim().parse::<u32>();
        self.limit.filled = None;
        match typed {
            Ok(gb) if (1..=MOST_GB).contains(&gb) => self.choose_limit(Some(gb), window, cx),
            _ => self.fill_limit(window, cx),
        }
    }

    /// Keeps a limit, after asking first if something goes because of it.
    fn choose_limit(&mut self, limit: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.model.read(cx).settings() else {
            return;
        };
        let kept = settings.backups_limit_gb;
        if limit == self.shown_limit(cx) {
            self.fill_limit(window, cx);
            return;
        }
        self.drop_question(window, cx);
        // Only a new or a lower limit deletes what would have stayed.
        match limit.filter(|gb| kept.is_none_or(|kept| *gb < kept)) {
            Some(gb) => self.ask_about(gb, window, cx),
            None if limit != kept => self.keep_limit(limit, cx),
            None => {}
        }
        self.fill_limit(window, cx);
        cx.notify();
    }

    /// Lets go of a limit that is asked about. No answer to it counts any more.
    fn drop_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.limit.chosen += 1;
        let asked = self.limit.wanted.take();
        if let Some(question) = asked.and_then(|wanted| wanted.question) {
            window.close_dialog_by_id(question, cx);
        }
        self.fill_limit(window, cx);
    }

    fn keep_limit(&self, limit: Option<u32>, cx: &mut App) {
        self.change(move |settings| settings.backups_limit_gb = limit, cx);
    }

    fn ask_about(&mut self, gb: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.limit.wanted = Some(Wanted {
            gb,
            question: None,
            shown: Vec::new(),
            see: cx.new(DoomedView::new),
            away: None,
        });
        self.count(gb, false, window, cx);
    }

    /// Finds out what goes with the limit that is wanted, to ask about it.
    /// `changed`: the answer before was for something else.
    fn count(&mut self, gb: u32, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let number = self.limit.chosen;
        let goes = self.model.read(cx).backend().total_backup_deletes(gb);
        cx.spawn_in(window, async move |page, cx| {
            let goes = goes.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.counted(number, gb, changed, goes, window, cx);
            });
        })
        .detach();
    }

    /// Asks about a limit that waited for the user to be back at it, with what
    /// goes by now.
    pub(super) fn resume_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.front || self.part != Part::Backup {
            return;
        }
        let Some(wanted) = &mut self.limit.wanted else {
            return;
        };
        if let Some(changed) = wanted.away.take() {
            let gb = wanted.gb;
            self.count(gb, changed, window, cx);
        }
    }

    /// What goes with the limit that was asked about is known.
    fn counted(
        &mut self,
        number: u64,
        gb: u32,
        changed: bool,
        goes: mcsm_core::Result<Vec<Doomed>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.limit.chosen != number {
            return;
        }
        match goes {
            Ok(goes) if goes.is_empty() => {
                self.limit.wanted = None;
                self.keep_limit(Some(gb), cx);
            }
            // Asked where it was chosen, or not at all.
            Ok(goes) if self.front && self.part == Part::Backup => {
                self.ask_to_shrink(number, goes, changed, window, cx);
            }
            Ok(_) => self.wait_for_the_user(changed),
            Err(error) => self.cannot_count(&error, cx),
        }
        self.fill_limit(window, cx);
        cx.notify();
    }

    fn wait_for_the_user(&mut self, changed: bool) {
        if let Some(wanted) = &mut self.limit.wanted {
            wanted.away = Some(changed);
        }
    }

    fn cannot_count(&mut self, error: &mcsm_core::Error, cx: &mut Context<Self>) {
        self.limit.wanted = None;
        tracing::warn!(kind = kind_of(error), "cannot tell what goes with a limit");
        let notice = explain(error);
        self.model.update(cx, |model, cx| {
            model.fail("설정을 저장하지 못했습니다", vec![notice], cx);
        });
    }

    /// Asks before the limit that is wanted, which deletes `goes`, is kept.
    /// `changed`: the answer before was for something else.
    fn ask_to_shrink(
        &mut self,
        number: u64,
        goes: Vec<Doomed>,
        changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let model = self.model.read(cx);
        let servers: Vec<(String, String)> = model
            .servers()
            .iter()
            .map(|item| (item.id.clone(), model.name_of(&item.id)))
            .collect();
        let Some(wanted) = &mut self.limit.wanted else {
            return;
        };
        wanted
            .see
            .update(cx, |see, cx| see.show(&goes, Some(&servers), changed, cx));
        let title = format!("자동 백업 {}개가 지워집니다", goes.len());
        wanted.shown = goes;
        let see = wanted.see.clone();
        let page = cx.entity().downgrade();
        wanted.question = Some(question(title, see, page, number, window, cx));
    }

    /// The user answered the question with that number. What goes with a yes is
    /// looked at again first.
    fn answer(&mut self, number: u64, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.limit.chosen != number {
            return;
        }
        if !keep {
            self.limit.wanted = None;
            self.fill_limit(window, cx);
            cx.notify();
            return;
        }
        let Some(wanted) = &mut self.limit.wanted else {
            return;
        };
        // It closes itself.
        wanted.question = None;
        let now = self
            .model
            .read(cx)
            .backend()
            .total_backup_deletes(wanted.gb);
        cx.spawn_in(window, async move |page, cx| {
            let now = now.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.agreed(number, now, window, cx);
            });
        })
        .detach();
    }

    /// What goes by now with the limit the user agreed to is known: if it is
    /// something else than they saw, they are asked again.
    fn agreed(
        &mut self,
        number: u64,
        now: mcsm_core::Result<Vec<Doomed>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.limit.chosen != number {
            return;
        }
        let Some(wanted) = &self.limit.wanted else {
            return;
        };
        match now {
            Ok(now) if now.is_empty() || now == wanted.shown => {
                let gb = wanted.gb;
                self.limit.wanted = None;
                self.keep_limit(Some(gb), cx);
            }
            Ok(now) if self.front && self.part == Part::Backup => {
                self.ask_to_shrink(number, now, true, window, cx);
            }
            Ok(_) => self.wait_for_the_user(true),
            Err(error) => self.cannot_count(&error, cx),
        }
        self.fill_limit(window, cx);
        cx.notify();
    }

    fn look_at_total(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(kept) = model.settings().map(|settings| settings.backups_limit_gb) else {
            return;
        };
        let backend = model.backend().clone();
        self.total.limit = Some(kept);
        self.total.looked += 1;
        let number = self.total.looked;
        cx.spawn(async move |page, cx| {
            let Ok(bytes) = backend.total_backup_bytes().await else {
                return;
            };
            // Over the limit, it matters whether something can still go.
            let stuck = match kept {
                Some(gb) if is_over(bytes, gb) => {
                    matches!(backend.total_backup_deletes(gb).await, Ok(doomed) if doomed.is_empty())
                }
                _ => false,
            };
            let _ = page.update(cx, |page, cx| {
                if page.total.looked == number {
                    page.total.bytes = Some(bytes);
                    page.total.stuck = stuck;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The limit of the backups of all servers, and what they take.
    pub(super) fn backups(&self, cx: &mut Context<Self>) -> Div {
        let limit = self.shown_limit(cx);
        // As the page of backups shows that its limit is passed.
        let shade = if self.total.stuck {
            color::WAIT
        } else {
            color::DIM
        };
        let taken = self.total.bytes.map(|bytes| {
            let said = format!("모두 {}", format_backup_size(bytes));
            div()
                .text_color(shade)
                .tabular()
                .child(line("backups-total", said))
        });
        // A number field would put the focus on a part of it without a name, and
        // would make a 1 of a 0 when it is left.
        let field = text_input(&self.limit.input, LIMIT_GB, Surface::Card)
            .mono()
            .disabled(limit.is_none());
        let page = cx.entity().downgrade();
        let on =
            switch("backups-limit", LIMIT, limit.is_some()).on_change(move |on, window, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.choose_limit(on.then_some(FIRST_GB), window, cx);
                });
            });
        let control = div()
            .flex()
            .items_center()
            .gap(size::CONTROL_GAP)
            .child(div().w(size::NUMBER_FIELD).child(field))
            .child(div().text_color(color::DIM).child("GB"))
            .child(on);
        setting_row(LIMIT, taken, control)
    }

    /// What is done for all servers, a line each.
    pub(super) fn server(&self, settings: &AppSettings, cx: &mut Context<Self>) -> [Div; 3] {
        let page = cx.entity().downgrade();
        let awake =
            switch("keep-awake", KEEP_AWAKE, settings.keep_awake).on_change(move |on, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.change(move |settings| settings.keep_awake = on, cx);
                });
            });
        let page = cx.entity().downgrade();
        let revive = switch("restart-after-crash", REVIVE, settings.restart_after_crash).on_change(
            move |on, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.change(move |settings| settings.restart_after_crash = on, cx);
                });
            },
        );
        let page = cx.entity().downgrade();
        let look = switch("look-at-address", LOOK, settings.look_at_address).on_change(
            move |on, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.change(move |settings| settings.look_at_address = on, cx);
                });
            },
        );
        [
            setting_row(KEEP_AWAKE, None::<Div>, awake),
            setting_row(REVIVE, None::<Div>, revive),
            setting_row(LOOK, None::<Div>, look),
        ]
    }

    /// Whether Windows starts the app.
    pub(super) fn with_windows_row(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.with_windows;
        let page = cx.entity().downgrade();
        let with_windows = switch("start-with-windows", WITH_WINDOWS, state.on == Some(true))
            .disabled(state.on.is_none() || state.reading || state.setting)
            .on_change(move |on, _, cx| {
                let _ = page.update(cx, |page, cx| page.start_with_windows(on, cx));
            });
        let note = line("start-with-windows-note", WITH_WINDOWS_NOTE);
        setting_row(WITH_WINDOWS, Some(note), with_windows)
    }
}

/// The question about a limit that deletes something.
fn question(
    title: String,
    see: Entity<DoomedView>,
    page: WeakEntity<AppSettingsPage>,
    number: u64,
    window: &mut Window,
    cx: &mut App,
) -> DialogId {
    let (yes, no) = (page.clone(), page);
    dialog(title)
        .body(move |_, _| see.clone())
        .on_cancel(move |window, cx| {
            let _ = no.update(cx, |page, cx| page.answer(number, false, window, cx));
        })
        // Nothing that is deleted comes back: a stray Enter does not answer.
        .careful_action(SHRINK, BtnStyle::Danger, move |window, cx| {
            let _ = yes.update(cx, |page, cx| page.answer(number, true, window, cx));
            true
        })
        .open(window, cx)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::TestAppContext;

    use super::*;
    use crate::{Desktop, Notification, app::Page, demo::DemoBackend};

    struct NoDesktop;

    impl Desktop for NoDesktop {
        fn quit(&self, _: &mut App) {}
        fn notify(&self, _: Notification) {}
        fn set_live(&self, _: usize) {}
        fn has_tray(&self) -> bool {
            true
        }
        fn minimize(&self, _: &mut Window) {}
    }

    /// No text says it: only the color of the size does.
    #[gpui_kit::test]
    fn the_size_is_marked_only_when_it_is_over_and_nothing_more_can_go(cx: &mut TestAppContext) {
        cx.update(mcsm_ui::init);
        let backend = Rc::new(DemoBackend::settings_mockup());
        let mut settings = backend.settings_now();
        settings.backups_limit_gb = Some(100);
        backend.set_settings(settings);
        let model = cx.update(|cx| AppModel::launch(backend.clone(), Rc::new(NoDesktop), cx));
        let page = cx.add_window({
            let model = model.clone();
            |window, cx| AppSettingsPage::new(model, window, cx)
        });
        cx.update(|cx| model.update(cx, |model, cx| model.open(Page::AppSettings, cx)));
        cx.run_until_parked();

        let mut marked = |bytes: u64, goes: usize| {
            backend.set_total_backup_deletes(goes);
            backend.set_total_backup_bytes(bytes);
            cx.run_until_parked();
            page.update(cx, |page, _, _| page.total.stuck).unwrap()
        };
        assert!(marked(130 * GIB, 0));
        assert!(!marked(130 * GIB, 2), "something can still go");
        assert!(!marked(100 * GIB, 0), "as much as the limit is not over it");
        assert!(marked(100 * GIB + 1, 0));
    }
}
