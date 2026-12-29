//! A server that is being made or added, and what became of it.

use gpui_kit::{
    AnyElement, Context, Div, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window, div,
};
use mcsm_core::{
    Error,
    install::Step,
    jobs::{JobState, JobView},
    model::ServerKind,
};
use mcsm_ui::{
    BtnStyle, Reveal, button, card, keyboard_scroll, moving_bar, progress_bar, reveal,
    reveal_drawn,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use super::{AddServerPage, SPIGOT_TAKES_LONG, caption, value};
use crate::{
    app::{Page, WAITS, Wanted},
    downloads::{can_cancel, doing, retry_label},
    messages::{explain, explain_warning},
    pages::object,
    shell::line,
};

/// As many of an installer's last lines as are shown.
const OUTPUT_LINES: usize = 50;

/// A line an installer printed, as plain text: without the colors and other
/// commands for a terminal.
pub fn plain_line(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\t' => plain.push(' '),
            '\x1b' | '\u{9b}' | '\u{9d}' => {
                let kind = match c {
                    '\u{9b}' => Some('['),
                    '\u{9d}' => Some(']'),
                    _ => chars.next(),
                };
                match kind {
                    // Up to the letter that ends the command.
                    Some('[') => {
                        chars.by_ref().find(|c| matches!(c, '@'..='~'));
                    }
                    // Up to the bell, or an escape and a backslash.
                    Some(']') => {
                        while let Some(c) = chars.next() {
                            if c == '\x07' || c == '\u{9c}' {
                                break;
                            }
                            if c == '\x1b' {
                                chars.next();
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            c if c.is_control() => {}
            c => plain.push(c),
        }
    }
    plain
}

/// Above the form: the latest server that could not be made, to get back to.
pub(super) fn failed_note(page: &AddServerPage, cx: &mut Context<AddServerPage>) -> Reveal<()> {
    reveal_drawn("failed", failed_card(page, cx))
}

fn failed_card(page: &AddServerPage, cx: &mut Context<AddServerPage>) -> Option<Div> {
    let form = page.form.read(cx);
    let packs = page.model.read(cx).pack_form().read(cx);
    let can_restore = |id| form.can_restore(id) || packs.can_restore(id);
    let job = page
        .model
        .read(cx)
        .downloads()
        .filter(|job| matches!(job.state, JobState::Failed(_)) && can_restore(job.id))
        .last()?;
    let did = if form.adds_folder(job.id) {
        "추가하지"
    } else {
        "만들지"
    };
    let said = format!("'{}'{} {did} 못했습니다", job.title, object(&job.title));
    let (model, id) = (page.model.clone(), job.id);
    Some(
        card()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(size::FORM_GAP)
            .mb(size::CARD_GAP)
            .px(size::FORM_PAD_X)
            .py(size::FORM_PAD_Y)
            .child(
                value("failed-note", said)
                    .flex_1()
                    .truncate()
                    .text_color(color::FAIL),
            )
            .child(
                button("failed-see", "자세히 보기", BtnStyle::Secondary)
                    .small()
                    .on_click(move |_, _, cx| {
                        model.update(cx, |model, cx| model.watch_job(id, cx));
                    }),
            ),
    )
}

/// Whether trying the same again cannot help: something has to be chosen anew
/// first. What can pass, such as no connection or a full disk, is not of these.
fn needs_change(error: &Error) -> bool {
    matches!(
        error,
        Error::BadValue { .. }
            | Error::AlreadyListed(_)
            | Error::Nested { .. }
            | Error::ConfigExists(_)
            | Error::UnknownVersion(_)
            | Error::UnknownBuild { .. }
            | Error::NoBuild(_)
            | Error::MissingLoader
            | Error::NoJava { .. }
            | Error::JavaTooOld { .. }
            | Error::NotJava(_)
            | Error::BadPack
            | Error::PackWithoutMods
            | Error::PackKindUnknown
            | Error::BuildGone
            | Error::PackOfAnother
            | Error::BadName(_)
            | Error::Exists { .. }
            | Error::FolderNotWritable(_)
            | Error::PathTooLong(_)
            | Error::NotAServer(_)
            | Error::UnsuitableFolder(_)
            | Error::BackupFolder { .. }
            | Error::OwnFolder(_)
            | Error::NoRights(_)
    )
}

/// What has to be said of a job beside how it ended.
fn warnings(job: &JobView) -> impl Iterator<Item = Div> {
    job.warnings.iter().enumerate().map(|(ix, warning)| {
        let notice = explain_warning(warning);
        let said = format!("{} {}", notice.what, notice.fix);
        value(format!("job-warning-{ix}"), said).text_color(color::WAIT)
    })
}

/// The box of the last lines an installer printed.
fn output_box(
    said: Vec<String>,
    scroll: &ScrollHandle,
    focus: &FocusHandle,
    window: &mut Window,
) -> impl IntoElement + use<> {
    let lines = div()
        .id("job-lines")
        .test_support()
        .max_h(size::OUTPUT_LINES)
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .p(size::FIELD_PAD)
        .pr(size::BAR_ROOM)
        .rounded(radius::CONTROL)
        .bg(color::MAIN)
        .text(text::CONSOLE)
        .text_color(color::DIM)
        .children(
            said.is_empty()
                .then(|| div().child(line("job-no-lines", "아직 설치 기록이 없습니다"))),
        )
        .children(said.into_iter().enumerate().map(|(ix, text_)| {
            let id = SharedString::from(format!("job-line-{ix}"));
            div().flex_none().child(line(id, text_))
        }));
    let lines = keyboard_scroll(lines, "설치 기록", radius::CONTROL, scroll, focus, window);
    with_scrollbar(lines, "job-lines-bar", scroll, Pixels::ZERO)
}

pub(super) fn view(
    page: &mut AddServerPage,
    job: &JobView,
    _: &mut Window,
    cx: &mut Context<AddServerPage>,
) -> AnyElement {
    let copy = page.model.read(cx).is_copy(job.id);
    let form = page.form.read(cx);
    let adds = form.adds_folder(job.id);
    let can_restore = form.can_restore(job.id);
    let spigot = form.job_kind(job.id) == Some(ServerKind::Spigot);
    let (id, title) = (job.id, job.title.clone());

    let heading = match &job.state {
        JobState::Active if adds => "서버 폴더를 추가하고 있습니다".to_string(),
        JobState::Active if copy => "서버를 복사하고 있습니다".to_string(),
        JobState::Active => "서버를 만들고 있습니다".to_string(),
        JobState::Done if adds => "서버를 추가했습니다".to_string(),
        JobState::Done if copy => "서버를 복사했습니다".to_string(),
        JobState::Done => "서버를 다 만들었습니다".to_string(),
        JobState::Failed(_) if adds => "서버를 추가하지 못했습니다".to_string(),
        JobState::Failed(_) if copy => "서버를 복사하지 못했습니다".to_string(),
        JobState::Failed(_) => "서버를 만들지 못했습니다".to_string(),
        JobState::Cancelled => explain(&Error::Cancelled).what,
    };
    // What there is to read of it, which scrolls above the buttons.
    let mut body = div()
        .flex()
        .flex_none()
        .flex_col()
        .gap(size::DIALOG_GAP)
        .child(
            div()
                .text(text::HEADING)
                .child(line("job-heading", heading)),
        );
    // At the foot of the card.
    let mut actions = div()
        .flex()
        .flex_none()
        .justify_end()
        .gap(size::CONTROL_GAP);

    match &job.state {
        JobState::Active => {
            body = body.child(value("job-doing", doing(job)).text_color(color::DIM));
            let bar = match job.total.filter(|total| *total > 0) {
                Some(total) => {
                    let done = job.done as f32 / total as f32;
                    let name = match job.step {
                        Step::Copy => format!("{title} 복사하는 중"),
                        _ => format!("{title} 받는 중"),
                    };
                    progress_bar(done, name.into())
                }
                // How much there is to do is not known.
                None => moving_bar(format!("{title} 진행").into()),
            };
            body = body.child(bar.id("job-bar"));
            if spigot && matches!(job.step, Step::Java | Step::Download | Step::Setup) {
                body = body.child(caption("job-slow", SPIGOT_TAKES_LONG));
            }
            let model = page.model.clone();
            let cancel = match () {
                () if adds => "추가 취소",
                () if copy => "복사 취소",
                () => "만들기 취소",
            };
            if can_cancel(job) {
                actions = actions.child(
                    button("job-cancel", "취소", BtnStyle::Secondary)
                        .name(cancel)
                        .on_click(move |_, _, cx| {
                            model.update(cx, |model, cx| model.cancel_job(id, cx));
                        }),
                );
            }
        }
        JobState::Done => {
            body = body.children(warnings(job));
            if let Some(server) = page.model.read(cx).leads_to(job) {
                let model = page.model.clone();
                actions = actions.child(
                    button("job-server", "서버 보기", BtnStyle::Primary).on_click(
                        move |_, _, cx| {
                            model.update(cx, |model, cx| model.show(&server, cx));
                        },
                    ),
                );
            }
        }
        JobState::Failed(_) | JobState::Cancelled => {
            let restores_pack = page.model.read(cx).pack_form().read(cx).can_restore(id);
            // Blue is the button that helps.
            let changes = matches!(&job.state, JobState::Failed(error) if needs_change(error))
                && (can_restore || restores_pack);
            let (retry_style, change_style) = match changes {
                true => (BtnStyle::Secondary, BtnStyle::Primary),
                false => (BtnStyle::Primary, BtnStyle::Secondary),
            };
            body = body.children(warnings(job));
            if let JobState::Failed(error) = &job.state {
                let notice = page.model.read(cx).job_failure(job.id, error);
                body = body
                    .child(value("job-what", notice.what).text_color(color::FAIL))
                    .child(value("job-fix", notice.fix).text_color(color::DIM));
            }
            let model = page.model.clone();
            let waits = model.read(cx).asks_rights(&Wanted::Retry(id));
            actions = actions.child(
                button("job-retry", retry_label(job), retry_style)
                    .turns(waits, WAITS)
                    .on_click(move |_, _, cx| {
                        model.update(cx, |model, cx| model.retry_job(id, cx));
                    }),
            );
            if can_restore {
                let (form, model) = (page.form.clone(), page.model.clone());
                let shown = cx.entity();
                let label = if adds {
                    "고쳐서 다시 추가하기"
                } else {
                    "고쳐서 다시 만들기"
                };
                actions = actions.child(button("job-change", label, change_style).on_click(
                    move |_, _, cx| {
                        // Opened before the tab is chosen: opening begins at a new server.
                        model.update(cx, |model, cx| model.open(Page::AddServer, cx));
                        form.update(cx, |form, cx| form.restore(id, cx));
                        let packs = model.read(cx).pack_form().clone();
                        packs.update(cx, |packs, cx| packs.set_front(false, cx));
                        let chose_build = form.read(cx).new.build.is_some();
                        shown.update(cx, |page, cx| {
                            page.builds_open |= chose_build;
                            cx.notify();
                        });
                    },
                ));
            }
            let model = page.model.clone();
            if restores_pack {
                actions = actions.child(
                    button("job-change", "고쳐서 다시 만들기", change_style).on_click(
                        move |_, _, cx| {
                            model.update(cx, |model, cx| model.open(Page::AddServer, cx));
                            let packs = model.read(cx).pack_form().clone();
                            packs.update(cx, |packs, cx| packs.restore(id, cx));
                        },
                    ),
                );
            }
        }
    }

    // Adding a folder runs no installer, and copying a server none either.
    if !adds && !copy {
        let open = page.output_open;
        let shown = cx.entity();
        let label = if open {
            "설치 기록 접기"
        } else {
            "설치 기록 보기"
        };
        body = body.child(
            div().flex().child(
                button("job-output", label, BtnStyle::Secondary)
                    .small()
                    .expanded(open)
                    .on_click(move |_, _, cx| {
                        shown.update(cx, |page, cx| {
                            page.output_open = !page.output_open;
                            cx.notify();
                        });
                    }),
            ),
        );
        // Only while it is shown, and on this thread: the lock is short.
        let shown = open.then(|| {
            let output = page.model.read(cx).backend().job_output(job.id);
            // A new line brings the box to its end.
            if page.output_last.as_ref() != output.last() {
                page.output_last = output.last().cloned();
                page.output_scroll.scroll_to_bottom();
            }
            let first = output.len().saturating_sub(OUTPUT_LINES);
            let lines: Vec<String> = output[first..]
                .iter()
                .map(|line| plain_line(line))
                .collect();
            (lines, page.output_scroll.clone(), page.output_focus.clone())
        });
        body = body.child(
            reveal(
                format!("job-record-{}", job.id),
                shown,
                |(said, scroll, focus), window, _| output_box(said, &scroll, &focus, window),
            )
            .gap(size::DIALOG_GAP),
        );
    }

    // It cuts at its edges, and the mark of the focus reaches past a button.
    let spill = size::FOCUS_LINE + size::FOCUS_GAP;
    let scrolled = div()
        .id("job-view")
        .test_support()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .p(spill)
        .pr(size::BAR_ROOM)
        .overflow_y_scroll()
        .track_scroll(&page.job_scroll)
        .child(body);
    // The bar stands in the padding of the card.
    let scrolled = with_scrollbar(scrolled, "job-view-bar", &page.job_scroll, Pixels::ZERO)
        .flex_1()
        .ml(-spill)
        .mr(-size::BAR_ROOM)
        .my(-spill);
    // The whole of the page, as the form it takes the place of.
    let card = card()
        .id("job-card")
        .test_support()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(size::DIALOG_GAP)
        .p(size::DIALOG_PAD)
        .child(scrolled)
        .child(actions);
    div()
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .child(card)
        .into_any_element()
}
