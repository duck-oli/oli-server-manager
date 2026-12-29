//! The box of a search: what is typed, and the order of what is found.

use std::{rc::Rc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    component::input::InputEvent, div,
};
use mcsm_core::content::modrinth::Sort;
use mcsm_ui::{IconName, InputState, Surface, select, text_input, tokens::size};

const SORTS: [(Sort, &str); 3] = [
    (Sort::Relevance, "관련도순"),
    (Sort::Downloads, "다운로드순"),
    (Sort::Updated, "최근 수정순"),
];
/// How long after the last letter the search is made.
const AFTER_TYPING: Duration = Duration::from_millis(300);

/// The box a name is typed into, with the order beside it. It tells
/// [`Searched`] a moment after the last letter, and right away of another order.
pub(crate) struct SearchBox {
    input: Entity<InputState>,
    name: SharedString,
    text: String,
    sort: Sort,
    typing: Option<Task<()>>,
    /// What stands between the box and the order.
    between: Option<Rc<dyn Fn() -> AnyElement>>,
    _typed: Subscription,
}

pub(crate) struct Searched;

impl EventEmitter<Searched> for SearchBox {}

impl SearchBox {
    /// `name` stands in the empty box and is what it is read as.
    pub(crate) fn new(
        name: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = name.into();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(name.clone()));
        let typed = cx.subscribe(&input, |search, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                search.later(cx);
            }
        });
        SearchBox {
            input,
            name,
            text: String::new(),
            sort: Sort::Relevance,
            typing: None,
            between: None,
            _typed: typed,
        }
    }

    /// Puts `between` between the box and the order.
    pub(crate) fn set_between(&mut self, between: impl Fn() -> AnyElement + 'static) {
        self.between = Some(Rc::new(between));
    }

    /// The field that is typed in.
    pub(crate) fn input(&self) -> Entity<InputState> {
        self.input.clone()
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn sort(&self) -> Sort {
        self.sort
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Takes what is typed once no more letters come for a moment.
    fn later(&mut self, cx: &mut Context<Self>) {
        self.typing = Some(cx.spawn(async move |search, cx| {
            cx.background_executor().timer(AFTER_TYPING).await;
            let _ = search.update(cx, |search, cx| {
                let text = search.input.read(cx).value().trim().to_string();
                if text != search.text {
                    search.text = text;
                    cx.emit(Searched);
                }
            });
        }));
    }
}

impl Render for SearchBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let orders: Vec<&str> = SORTS.iter().map(|(_, name)| *name).collect();
        let chosen = SORTS.iter().position(|(sort, _)| *sort == self.sort);
        let search = cx.entity().downgrade();
        div()
            .flex()
            .items_center()
            .gap(size::CONTROL_GAP)
            .child(div().flex_1().min_w_0().child(
                text_input(&self.input, self.name.clone(), Surface::Main).icon(IconName::Search),
            ))
            .children(self.between.as_ref().map(|between| between()))
            .child(div().flex_none().w(size::FOUND_SORT).child(
                select("found-sort", "정렬", &orders, chosen, Surface::Main).on_select(
                    move |ix, _, cx| {
                        let _ = search.update(cx, |search, cx| {
                            if let Some((sort, _)) = SORTS.get(ix)
                                && *sort != search.sort
                            {
                                search.sort = *sort;
                                // What is typed goes with it, and is not
                                // searched once more after its moment.
                                search.typing = None;
                                search.text = search.input.read(cx).value().trim().to_string();
                                cx.emit(Searched);
                            }
                        });
                    },
                ),
            ))
    }
}
