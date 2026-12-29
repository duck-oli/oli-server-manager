//! The command line below the console: the field, sending, and why a command
//! cannot go. What is typed and sent is kept by the model, for each server.

use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Window,
    component::input::{MoveDown, MoveUp},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::run::RunState;
use mcsm_ui::{
    IconName, InputState, Surface, icon_button, text_input,
    tokens::{StyledText as _, color, radius, size, text},
};

use super::OverviewPage;
use crate::{command_line::CommandLine, shell::line};

/// Said while the answer to a command takes long.
const WAITING: &str = "서버의 답을 기다리는 중입니다";

/// Whether the chosen server takes commands now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Typing {
    Yes,
    /// It is being started and has no process yet.
    Preparing,
    /// An earlier run of the app left it running, with no way to talk to it.
    Left,
    /// It is not known yet whether that is so.
    Checking,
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
            RunState::Left { .. } => Typing::Left,
            RunState::Unknown => Typing::Checking,
            RunState::Stopped | RunState::Crashed { .. } if starting => Typing::Preparing,
            RunState::Stopped | RunState::Crashed { .. } => Typing::Off,
        }
    }

    /// How one looks, in the field that takes one.
    fn placeholder(self) -> &'static str {
        match self {
            Typing::Yes => "명령어 입력 (예: say 안녕하세요)",
            _ => "",
        }
    }

    /// Why no command goes. It is said above the field, where it is read as
    /// well as any other line: in a field that is off it can hardly be.
    fn why(self) -> Option<&'static str> {
        match self {
            Typing::Yes => None,
            Typing::Preparing => {
                Some("서버를 켤 준비를 하고 있습니다. 곧 명령어를 보낼 수 있습니다")
            }
            Typing::Left => Some("구동기 밖에서 켜져 있어 명령어를 보낼 수 없습니다"),
            Typing::Checking => Some("서버가 켜져 있는지 확인하고 있습니다"),
            Typing::Off => Some("서버를 켜면 명령어를 보낼 수 있습니다"),
        }
    }
}

/// The field of one server. Another server gets a new one, so that nothing of one
/// can be undone into the field of another.
pub(super) struct Command {
    pub(super) input: Entity<InputState>,
    typing: Typing,
    /// The revision of the server's text that the field has taken over.
    taken: Option<u64>,
    _events: Subscription,
}

impl Command {
    pub(super) fn new(window: &mut Window, cx: &mut Context<OverviewPage>) -> Command {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(Typing::Off.placeholder()));
        let _events = cx.subscribe_in(&input, window, OverviewPage::on_input);
        Command {
            input,
            typing: Typing::Off,
            taken: None,
            _events,
        }
    }

    /// Takes over the text of the server, if it changed other than by typing.
    pub(super) fn take_over(
        &mut self,
        command_line: Option<(String, u64)>,
        window: &mut Window,
        cx: &mut Context<OverviewPage>,
    ) {
        let Some((text, revision)) = command_line else {
            return;
        };
        if self.taken == Some(revision) {
            return;
        }
        self.taken = Some(revision);
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    pub(super) fn set_typing(
        &mut self,
        typing: Typing,
        window: &mut Window,
        cx: &mut Context<OverviewPage>,
    ) {
        if typing == self.typing {
            return;
        }
        self.typing = typing;
        self.input.update(cx, |input, cx| {
            input.set_placeholder(typing.placeholder(), window, cx)
        });
    }
}

impl OverviewPage {
    pub(super) fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        if self.command.typing != Typing::Yes {
            return;
        }
        let sent = self
            .model
            .update(cx, |model, cx| model.send_command(&id, cx));
        if sent {
            // The answer to it comes at the end.
            self.log.follow();
        }
    }

    fn recall(&mut self, older: bool, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        if self.command.typing != Typing::Yes {
            return;
        }
        self.model
            .update(cx, |model, cx| model.recall_command(&id, older, cx));
    }

    pub(super) fn command_line(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let command = &self.command;
        let model = self.model.read(cx);
        let kept = self.server.as_deref().and_then(|id| model.command_line(id));
        let waiting = kept.is_some_and(CommandLine::is_waiting);
        let off = command.typing != Typing::Yes;
        // Why what is there was not taken or cannot go, or that it is on its way.
        let said = if kept.is_some_and(CommandLine::takes_long) {
            Some(("command-waiting", WAITING.to_string(), color::DIM))
        } else {
            let refusal = kept.and_then(CommandLine::refusal).map(str::to_string);
            let cannot = off && !waiting && kept.is_some_and(|kept| !kept.text().is_empty());
            let why = command.typing.why().map(str::to_string);
            refusal
                .or_else(|| why.clone().filter(|_| cannot))
                .map(|why| ("command-refused", why, color::FAIL))
                .or_else(|| why.map(|why| ("command-off", why, color::DIM)))
        };
        let focused = command.input.focus_handle(cx).is_focused(window) && !off;
        let field = text_input(&command.input, "서버 명령어", Surface::Card)
            .mono()
            .read_only(waiting)
            .disabled(off);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .when_some(said, |this, (id, said, color)| {
                this.child(
                    div()
                        .px(size::CONSOLE_PAD_X)
                        .pb(size::FIELD_ERROR_GAP)
                        .text(text::CAPTION)
                        .text_color(color)
                        .child(line(id, said)),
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
                    .capture_action(cx.listener(|page, _: &MoveUp, _, cx| {
                        cx.stop_propagation();
                        page.recall(true, cx);
                    }))
                    .capture_action(cx.listener(|page, _: &MoveDown, _, cx| {
                        cx.stop_propagation();
                        page.recall(false, cx);
                    }))
                    .child(div().flex_1().min_w_0().child(field))
                    .child(
                        icon_button("send", IconName::ArrowUp, "보내기")
                            .in_field()
                            .disabled(off || waiting)
                            .on_click(cx.listener(|page, _, _, cx| page.submit(cx))),
                    ),
            )
    }
}
