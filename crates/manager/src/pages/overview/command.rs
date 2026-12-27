//! The command line below the console: sending, the commands of before, and why
//! one cannot go.

use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Window,
    component::input::{MoveDown, MoveUp},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{Error, run::RunState};
use mcsm_ui::{
    IconName, InputState, Surface, icon_button, text_input,
    tokens::{StyledText as _, color, radius, size, text},
};

use super::OverviewPage;
use crate::{
    messages::{explain, kind_of},
    shell::line,
};

/// Whether the chosen server takes commands now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Typing {
    Yes,
    /// It is being started and has no process yet.
    Preparing,
    #[default]
    Off,
}

impl Typing {
    /// `starting`: a start of it is under way.
    pub(super) fn of(state: &RunState, starting: bool) -> Typing {
        match state {
            RunState::Starting { .. } | RunState::Running { .. } | RunState::Stopping { .. } => {
                Typing::Yes
            }
            RunState::Stopped | RunState::Crashed { .. } if starting => Typing::Preparing,
            RunState::Stopped | RunState::Crashed { .. } => Typing::Off,
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Typing::Yes => "명령어 입력 (예: say 안녕하세요)",
            Typing::Preparing => "서버를 켤 준비를 하고 있습니다. 곧 명령어를 보낼 수 있습니다",
            Typing::Off => "서버를 켜면 명령어를 보낼 수 있습니다",
        }
    }
}

pub(super) struct Command {
    pub(super) input: Entity<InputState>,
    typing: Typing,
    /// Which of the commands of before is in the field.
    recalled: Option<usize>,
    /// What was typed before the first of them was called back.
    draft: String,
    /// Why the last command was not taken.
    refusal: Option<String>,
    _events: Subscription,
}

impl Command {
    pub(super) fn new(window: &mut Window, cx: &mut Context<OverviewPage>) -> Command {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(Typing::Off.placeholder()));
        let _events = cx.subscribe_in(&input, window, OverviewPage::on_input);
        Command {
            input,
            typing: Typing::Off,
            recalled: None,
            draft: String::new(),
            refusal: None,
            _events,
        }
    }

    fn set(&self, value: &str, window: &mut Window, cx: &mut App) {
        let value = value.to_string();
        self.input
            .update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// For another server: nothing typed for one goes to another.
    pub(super) fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.set("", window, cx);
        self.recalled = None;
        self.draft.clear();
        self.refusal = None;
    }

    pub(super) fn set_typing(&mut self, typing: Typing, window: &mut Window, cx: &mut App) {
        if typing == self.typing {
            return;
        }
        self.typing = typing;
        // What was said of a command belongs to how the server stood then.
        self.refusal = None;
        self.input.update(cx, |input, cx| {
            input.set_placeholder(typing.placeholder(), window, cx)
        });
    }

    /// The user changed what is in the field.
    pub(super) fn changed(&mut self) {
        self.recalled = None;
        self.refusal = None;
    }

    /// Puts the command before or after the one in the field there.
    fn recall(&mut self, commands: &[String], older: bool, window: &mut Window, cx: &mut App) {
        let Some(newest) = commands.len().checked_sub(1) else {
            return;
        };
        let at = match self.recalled {
            None if older => {
                self.draft = self.value(cx);
                newest
            }
            None => return,
            Some(at) if older => at.saturating_sub(1),
            Some(at) if at < newest => at + 1,
            Some(_) => {
                self.recalled = None;
                let draft = std::mem::take(&mut self.draft);
                self.set(&draft, window, cx);
                return;
            }
        };
        self.recalled = Some(at);
        if let Some(command) = commands.get(at) {
            self.set(command, window, cx);
        }
    }

    /// The reason beside the field: of a refused command, or why what is there
    /// cannot go.
    fn said(&self, cx: &App) -> Option<String> {
        self.refusal.clone().or_else(|| {
            let waiting = self.typing != Typing::Yes && !self.value(cx).is_empty();
            waiting.then(|| self.typing.placeholder().to_string())
        })
    }
}

/// Why a command was not taken, in words for the user.
fn refusal(error: &Error) -> String {
    match error {
        Error::BadValue { .. } => {
            "명령어에 탭이나 제어 문자를 넣을 수 없습니다. 지우고 다시 보내세요.".to_string()
        }
        error => {
            let notice = explain(error);
            format!("{} {}", notice.what, notice.fix)
        }
    }
}

impl OverviewPage {
    /// Sends what is in the field, without a leading `/`.
    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        if self.command.typing != Typing::Yes {
            return;
        }
        let typed = self.command.value(cx);
        let command = typed.strip_prefix('/').unwrap_or(&typed);
        if command.trim().is_empty() {
            return;
        }
        let sent = self.model.read(cx).backend().send(&id, command);
        self.model
            .update(cx, |model, _| model.remember_command(&id, &typed));
        self.command.clear(window, cx);
        // The answer to it comes at the end.
        self.log.follow();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let Err(error) = sent.await else { return };
            // Never the command: a player's password can be in it.
            tracing::warn!(server = %id, kind = kind_of(&error), "a command was not taken");
            let _ = this.update_in(cx, |page, window, cx| {
                if page.server.as_deref() != Some(&id) {
                    return;
                }
                if page.command.value(cx).is_empty() {
                    page.command.set(&typed, window, cx);
                }
                page.command.refusal = Some(refusal(&error));
                cx.notify();
            });
        })
        .detach();
    }

    fn recall(&mut self, older: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        if self.command.typing != Typing::Yes {
            return;
        }
        let commands = self.model.read(cx).commands(&id).to_vec();
        self.command.recall(&commands, older, window, cx);
        cx.notify();
    }

    pub(super) fn command_line(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let command = &self.command;
        let off = command.typing != Typing::Yes;
        let focused = command.input.focus_handle(cx).is_focused(window) && !off;
        let said = command.said(cx);
        let field = text_input(&command.input, "서버 명령어", Surface::Card)
            .mono()
            .disabled(off);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .when_some(said, |this, said| {
                this.child(
                    div()
                        .px(size::CONSOLE_PAD_X)
                        .pb(size::FIELD_ERROR_GAP)
                        .text(text::CAPTION)
                        .text_color(color::FAIL)
                        .child(line("command-refused", said)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .mx(size::COMMAND_MARGIN)
                    .mb(size::COMMAND_MARGIN)
                    .py(size::COMMAND_PAD_Y)
                    .pr(size::COMMAND_PAD)
                    .rounded(radius::CONTROL)
                    .bg(if focused {
                        color::FIELD_FOCUS
                    } else {
                        color::MAIN
                    })
                    // Before the field takes the arrows for its cursor.
                    .capture_action(cx.listener(|page, _: &MoveUp, window, cx| {
                        cx.stop_propagation();
                        page.recall(true, window, cx);
                    }))
                    .capture_action(cx.listener(|page, _: &MoveDown, window, cx| {
                        cx.stop_propagation();
                        page.recall(false, window, cx);
                    }))
                    .child(div().flex_1().min_w_0().child(field))
                    .child(
                        icon_button("send", IconName::ArrowUp, "보내기")
                            .in_field()
                            .disabled(off)
                            .on_click(cx.listener(|page, _, window, cx| page.submit(window, cx))),
                    ),
            )
    }
}
