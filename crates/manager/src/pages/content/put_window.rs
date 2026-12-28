//! The window for own files: where to let them go, the buttons that pick them,
//! and the address to download one from. What is chosen there is handed to the
//! page, which puts it in as what is let go of on it.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, WeakEntity,
    Window,
    component::{WindowExt as _, dialog::DialogId},
    div,
    prelude::FluentBuilder as _,
};
use mcsm_core::content::{Own, Tab};
use mcsm_ui::{
    BtnStyle, InputState, Surface,
    bar::format_file_size,
    button, dialog,
    fields::InputEvent,
    text_input,
    tokens::StyledText as _,
    tokens::{color, radius, size, text as style},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{ContentPage, put::Source, text};
use crate::{
    backend::Backend,
    messages::{Notice, explain, kind_of},
    pages::files::pointer_is_back,
    shell::line,
};

impl ContentPage {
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
                    page.put_own(sources, window, cx);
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
