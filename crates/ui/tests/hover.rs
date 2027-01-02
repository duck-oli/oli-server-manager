//! The colour of words under the mouse, and after it.
//!
//! No query of a test says in what colour a word was painted, but GPUI asks the
//! text system about the colour of every glyph it paints: [`Inks`] keeps them.

use std::{
    borrow::Cow,
    cell::Cell,
    fs,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Bounds, Context, DevicePixels, Font, FontId,
    FontMetrics, FontRun, GlyphId, Hsla, IntoElement, LineLayout, Modifiers, NoopTextSystem,
    ParentElement as _, Pixels, PlatformTextSystem, Render, RenderGlyphParams, Size, Styled as _,
    TestAppContext, TestDispatcher, TextRenderingMode, VisualTestContext, Window,
    base::Root,
    div, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_ui::{
    Chip, IconName, SideItem, SideRow, TabItem, choice_chips, nav_item, nav_menu, segmented,
    side_list, tabs, tokens::color,
};

#[derive(Default)]
struct Inks(Mutex<Vec<Hsla>>);

impl PlatformTextSystem for Inks {
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.0.lock().unwrap().push(color);
        0
    }

    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> gpui_kit::Result<()> {
        NoopTextSystem.add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        NoopTextSystem.all_font_names()
    }

    fn font_id(&self, font: &Font) -> gpui_kit::Result<FontId> {
        NoopTextSystem.font_id(font)
    }

    fn font_metrics(&self, font: FontId) -> FontMetrics {
        NoopTextSystem.font_metrics(font)
    }

    fn typographic_bounds(&self, font: FontId, glyph: GlyphId) -> gpui_kit::Result<Bounds<f32>> {
        NoopTextSystem.typographic_bounds(font, glyph)
    }

    fn advance(&self, font: FontId, glyph: GlyphId) -> gpui_kit::Result<Size<f32>> {
        NoopTextSystem.advance(font, glyph)
    }

    fn glyph_for_char(&self, font: FontId, ch: char) -> Option<GlyphId> {
        NoopTextSystem.glyph_for_char(font, ch)
    }

    fn glyph_raster_bounds(
        &self,
        glyph: &RenderGlyphParams,
    ) -> gpui_kit::Result<Bounds<DevicePixels>> {
        NoopTextSystem.glyph_raster_bounds(glyph)
    }

    fn rasterize_glyph(
        &self,
        glyph: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> gpui_kit::Result<(Size<DevicePixels>, Vec<u8>)> {
        NoopTextSystem.rasterize_glyph(glyph, bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        NoopTextSystem.layout_line(text, font_size, runs)
    }

    fn recommended_rendering_mode(&self, font: FontId, font_size: Pixels) -> TextRenderingMode {
        NoopTextSystem.recommended_rendering_mode(font, font_size)
    }
}

/// Two choices, "a" and "bb", of which the one at the given place is chosen.
type Part = fn(usize, Rc<Cell<usize>>) -> AnyElement;

struct Host {
    part: Part,
    chosen: Rc<Cell<usize>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(color::MAIN)
            .child((self.part)(self.chosen.get(), self.chosen.clone()))
    }
}

struct Stage {
    cx: TestAppContext,
    window: AnyWindowHandle,
    inks: Arc<Inks>,
    chosen: Rc<Cell<usize>>,
}

impl Stage {
    fn new(part: Part) -> Stage {
        let inks = Arc::new(Inks::default());
        let dispatcher = TestDispatcher::new(0);
        let mut cx = TestAppContext::build_with_text_system(dispatcher, None, inks.clone());
        cx.update(mcsm_ui::init);
        let chosen = Rc::new(Cell::new(1));
        let host = Host {
            part,
            chosen: chosen.clone(),
        };
        let window = cx.open_window(size(px(600.), px(400.)), |window, cx| {
            let view = cx.new(|_| host);
            Root::new(view, window, cx)
        });
        let mut stage = Stage {
            cx,
            window: window.into(),
            inks,
            chosen,
        };
        stage.frame(|window, _| window.activate_window());
        stage
    }

    fn frame<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let result = self
            .cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        self.cx.run_until_parked();
        result
    }

    /// The pointer goes to the choice called `name`.
    fn point(&mut self, name: &'static str) {
        let at = self.frame(|window, _| window.find_by_label(name).bounds().center());
        VisualTestContext::from_window(self.window, &self.cx).simulate_mouse_move(
            at,
            None,
            Modifiers::default(),
        );
        self.cx.run_until_parked();
    }

    fn click(&mut self, name: &'static str) {
        self.point(name);
        let at = self.frame(|window, _| window.find_by_label(name).bounds().center());
        VisualTestContext::from_window(self.window, &self.cx)
            .simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    /// The colours of the words "a" and "bb" once everything has come to rest.
    fn words(&mut self) -> [Hsla; 2] {
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
        self.frame(|_, _| ());
        self.inks.0.lock().unwrap().clear();
        self.frame(|window, _| window.refresh());
        self.frame(|_, _| ());
        let inks = self.inks.0.lock().unwrap();
        // One "a" and two "b" are the last that were painted.
        assert!(inks.len() >= 3, "{inks:?}");
        let last = &inks[inks.len() - 3..];
        assert_eq!(last[1], last[2]);
        [last[0], last[1]]
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.cx.update(|cx| cx.shutdown());
        self.cx.run_until_parked();
    }
}

/// The words of what was chosen before are dim again, and those under the
/// pointer are bright, though the pointer has not moved since it chose.
fn the_line_before_is_dim(part: Part) {
    let mut stage = Stage::new(part);
    let (dim, bright) = (Hsla::from(color::DIM), Hsla::from(color::TEXT));
    assert_eq!(stage.words(), [dim, bright], "as it opens");

    stage.point("a");
    assert_eq!(stage.words(), [bright, bright], "under the pointer");

    stage.click("a");
    assert_eq!(stage.chosen.get(), 0);
    stage.click("bb");
    assert_eq!(stage.chosen.get(), 1);
    assert_eq!(stage.words(), [dim, bright], "the one before");
}

#[test]
fn a_line_of_the_menu_that_was_left_is_dim() {
    the_line_before_is_dim(|chosen, to| {
        let item = |ix: usize, name: &'static str| {
            let to = to.clone();
            nav_item(name, IconName::Folder, name, chosen == ix, None, false).on_click(
                move |_, window, _| {
                    to.set(ix);
                    window.refresh();
                },
            )
        };
        nav_menu("menu", false)
            .child(item(0, "a"))
            .child(item(1, "bb"))
            .into_any_element()
    });
}

#[test]
fn a_segment_that_was_left_is_dim() {
    the_line_before_is_dim(|chosen, to| {
        segmented("row", &["a", "bb"], chosen)
            .on_select(move |ix, window, _| {
                to.set(ix);
                window.refresh();
            })
            .into_any_element()
    });
}

#[test]
fn a_tab_that_was_left_is_dim() {
    the_line_before_is_dim(|chosen, to| {
        tabs("row", &[TabItem::new("a"), TabItem::new("bb")], chosen)
            .on_select(move |ix, window, _| {
                to.set(ix);
                window.refresh();
            })
            .into_any_element()
    });
}

#[test]
fn a_line_of_a_side_list_that_was_left_is_dim() {
    the_line_before_is_dim(|chosen, to| {
        let rows = [
            SideRow::Item(SideItem::new("a")),
            SideRow::Item(SideItem::new("bb")),
        ];
        div()
            .w(px(200.))
            .h(px(200.))
            .flex()
            .flex_col()
            .child(
                side_list("row", &rows, chosen).on_select(move |ix, window, _| {
                    to.set(ix);
                    window.refresh();
                }),
            )
            .into_any_element()
    });
}

#[test]
fn a_chip_that_was_left_is_dim() {
    the_line_before_is_dim(|chosen, to| {
        choice_chips("row", vec![Chip::new("a"), Chip::new("bb")], Some(chosen))
            .on_select(move |ix, window, _| {
                to.set(ix);
                window.refresh();
            })
            .into_any_element()
    });
}

// What keeps the pointer

/// GPUI notes whether the pointer is on an element only for one with an id. Without one
/// the look comes and goes only as something else has the page drawn again. What goes by
/// its group (`group_hover`) needs none.
#[test]
fn what_looks_different_under_the_pointer_has_an_id() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (mut seen, mut without) = (0, Vec::new());
    for name in ["ui", "manager", "launcher"] {
        let mut folders = vec![crates.join(name).join("src")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let code = code_of(&fs::read_to_string(&path).unwrap());
                let calls = [".hover(", ".hover_unless("];
                for (at, _) in calls.iter().flat_map(|call| code.match_indices(call)) {
                    seen += 1;
                    if !has_id(&code, at) {
                        let line = code[..at].matches('\n').count() + 1;
                        without.push(format!("{}:{line}", path.display()));
                    }
                }
            }
        }
    }
    assert!(seen > 30, "{seen}");
    assert!(without.is_empty(), "{without:#?}");
}

/// Without the comments, line for line.
fn code_of(source: &str) -> String {
    let lines = source.lines().map(|line| match line.trim_start() {
        text if text.starts_with("//") => "",
        _ => line,
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Whether the element at whose chain of calls `at` is has an id. That of `this`, as a
/// closure has it, is the one of the chain around it.
fn has_id(code: &str, mut at: usize) -> bool {
    loop {
        let (calls, begin) = chain(code, at);
        // The choices of a list get theirs with their place in it, and what is done
        // for any element, as `HoverUnless` does, is looked at where that is called.
        let ids = [".id(", "Button::new(", ".radio(", ".choice("];
        if calls == "self.hover()" || ids.iter().any(|id| calls.contains(id)) {
            return true;
        }
        let first = calls.split('.').next().unwrap_or_default();
        let is_name = first.chars().all(|one| one.is_alphanumeric() || one == '_');
        match around(code, begin) {
            Some(around) if is_name => at = around,
            _ => return false,
        }
    }
}

/// The calls of a chain without what is in their brackets, and where it begins.
fn chain(code: &str, at: usize) -> (String, usize) {
    let (mut begin, mut depth) = (0, 0);
    for (ix, one) in code[..at].char_indices().rev() {
        match one {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' if depth > 0 => depth -= 1,
            '(' | '[' | '{' | ';' | ',' | '=' | '|' if depth == 0 => {
                begin = ix + 1;
                break;
            }
            _ => {}
        }
    }
    let (mut calls, mut depth) = (String::new(), 0);
    for one in code[begin..].chars() {
        match one {
            ')' | ']' | '}' if depth == 0 => break,
            ')' | ']' | '}' => depth -= 1,
            ';' | ',' if depth == 0 => break,
            _ => {}
        }
        if depth == 0 && !one.is_whitespace() {
            calls.push(one);
        }
        if matches!(one, '(' | '[' | '{') {
            depth += 1;
        }
    }
    (calls, begin)
}

/// The call in whose brackets this is.
fn around(code: &str, at: usize) -> Option<usize> {
    let mut depth = 0;
    for (ix, one) in code[..at].char_indices().rev() {
        match one {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' if depth > 0 => depth -= 1,
            '(' => return Some(ix),
            _ => {}
        }
    }
    None
}
