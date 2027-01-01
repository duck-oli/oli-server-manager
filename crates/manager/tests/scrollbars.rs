//! The scroll bar has room of its own: it stands in the margin of a page, or
//! inside a card or a window beside the lines, and nothing of the content comes
//! near it. Pages of cards end where the buttons above them do.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Background, Bounds, Entity, Pixels, Role,
    TestAppContext, VisualTestContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::run::RunState;
use mcsm_manager::{
    AppModel, ContentDemo, Desktop, Notification, PackDemo, Page, demo::DemoBackend,
    open_main_window,
};
use mcsm_ui::tokens::{color, motion, size as sizes};

mod common;

struct NoDesktop;

impl Desktop for NoDesktop {
    fn quit(&self, _: &mut App) {}
    fn notify(&self, _: Notification) {}
    fn set_live(&self, _: usize) {}
    fn has_tray(&self) -> bool {
        false
    }
    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    backend: Rc<DemoBackend>,
    model: Entity<AppModel>,
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), Rc::new(NoDesktop), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run { backend, model };
    let window = run.window(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run
}

impl Run {
    fn window(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.read(|cx| self.model.read(cx).window())
            .expect("the window is open")
    }

    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = self.window(cx);
        let result = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        result
    }

    /// Makes the window this large. What a page shows of a demo arrives with a
    /// later frame.
    fn sized(&self, cx: &mut TestAppContext, width: f32, height: f32) {
        let window = self.window(cx);
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        self.step(cx, |_, _| {});
    }

    fn model(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut AppModel, &mut gpui_kit::Context<AppModel>),
    ) {
        cx.update(|cx| self.model.update(cx, f));
        // What a page shows of a demo waits for its lists and then a moment.
        for _ in 0..3 {
            cx.run_until_parked();
            self.step(cx, |_, _| {});
            cx.executor().advance_clock(motion::TOAST / 2);
        }
        self.step(cx, |_, _| {});
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    /// The bounds of each surface of `color` that is painted.
    fn surfaces(&self, cx: &mut TestAppContext, of: gpui_kit::Rgba) -> Vec<Bounds<Pixels>> {
        self.step(cx, |window, _| {
            let scale = window.scale_factor();
            let wanted = Background::from(of);
            window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background == wanted)
                .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
                .collect()
        })
    }

    /// There is a bar at the right of `id`, and everything painted where it is
    /// ends 4 px before it, also when the pointer widens it by 2, or is what it
    /// stands on: `under`.
    #[track_caller]
    fn clear_bar(
        &self,
        cx: &mut TestAppContext,
        id: &'static str,
        under: &[gpui_kit::Rgba],
    ) -> Bounds<Pixels> {
        let (thumb, near) = self.step(cx, |window, _| {
            let thumb = common::thumb(window, id).unwrap_or_else(|| panic!("no bar at {id}"));
            let scale = window.scale_factor();
            let wide = window.viewport_size().width;
            let near: Vec<(Bounds<Pixels>, Background)> = window
                .painted_quads()
                .iter()
                .filter(|quad| !quad.background.is_transparent())
                .filter_map(|quad| {
                    let at = quad.bounds.map(|part| px(part.0 / scale));
                    let cut = quad.content_mask.bounds.map(|part| px(part.0 / scale));
                    let at = at.intersect(&cut);
                    let beside = at.top() < thumb.bottom() && at.bottom() > thumb.top();
                    // What the bar stands on, and the window and the page behind
                    // all of it, which reach the right edge of the window.
                    let behind = [color::MAIN, color::RAIL]
                        .iter()
                        .any(|of| quad.background == Background::from(*of));
                    let ground = under
                        .iter()
                        .any(|of| quad.background == Background::from(*of))
                        || behind && at.right() >= wide - px(1.) && at.left() <= thumb.left();
                    // A piece of the thumb.
                    let itself = quad.background == Background::from(color::RAISED)
                        && at.left() >= thumb.left()
                        && at.right() <= thumb.right();
                    // The dark behind a window lies over the whole of the rest.
                    let dark = at.size.width >= wide - px(1.);
                    let clear =
                        at.right() + px(6.) <= thumb.left() || at.left() >= thumb.right() + px(4.);
                    let there = at.size.width > px(0.) && at.size.height > px(0.);
                    (there && beside && !ground && !dark && !itself && !clear)
                        .then_some((at, quad.background))
                })
                .collect();
            (thumb, near)
        });
        assert!(near.is_empty(), "near the bar {thumb:?} of {id}: {near:#?}");
        thumb
    }

    /// No bar is drawn at `id` in a window so high that all of it is seen.
    #[track_caller]
    fn none_when_it_fits(&self, cx: &mut TestAppContext, id: &'static str) {
        self.sized(cx, 940., 2400.);
        assert!(
            !self.step(cx, |window, _| common::has_thumb(window, id)),
            "a bar at {id} with nothing to scroll"
        );
    }

    /// The bar of the list at the left of a page stands in the gap before the
    /// cards: its lines stay `wide`, and nothing comes near it.
    #[track_caller]
    fn clear_list_bar(&self, cx: &mut TestAppContext, wide: Pixels) {
        let thumb = self.clear_bar(cx, "side-scroll", &[color::MAIN]);
        let lines = self.step(cx, |window, _| {
            window
                .find_all_by_role(Role::Tab)
                .iter()
                .map(|line| line.bounds())
                .collect::<Vec<_>>()
        });
        for line in &lines {
            assert_eq!(line.size.width, wide, "a line of the list");
        }
        let right = lines[0].right();
        assert!(
            right <= thumb.left() && thumb.right() <= right + sizes::SIDE_BESIDE,
            "the bar {thumb:?} is not in the gap after {right:?}"
        );
    }

    /// The bar of a list stands clear of its lines.
    #[track_caller]
    fn clear_of(&self, cx: &mut TestAppContext, lines: &'static str, thumb: Bounds<Pixels>) {
        let lines = self.step(cx, |window, _| window.find(lines).bounds());
        assert!(
            lines.right() + px(6.) <= thumb.left(),
            "lines {lines:?} under the bar {thumb:?}"
        );
    }

    /// The bar of a window stands in its margin: the lines of `region` end
    /// where the button `beside` below them does.
    #[track_caller]
    fn lines_end_at(&self, cx: &mut TestAppContext, region: &'static str, beside: &str) {
        let (region, button) = self.step(cx, |window, _| {
            (
                window.find(region).bounds(),
                window.find_by_label(beside).bounds(),
            )
        });
        assert_eq!(region.right() - sizes::BAR_ROOM, button.right());
    }

    /// A page of cards ends where the title and the buttons above it do.
    #[track_caller]
    fn cards_in_line(&self, cx: &mut TestAppContext) {
        let wide = self.step(cx, |window, _| window.viewport_size().width);
        let right = wide - sizes::PAGE_PAD_X;
        let cards = self.surfaces(cx, color::CARD);
        let edge = cards
            .iter()
            .map(|card| card.right())
            .fold(px(0.), |edge, at| if at > edge { at } else { edge });
        assert!(
            (edge - right).abs() < px(1.),
            "the cards end at {edge:?}, the buttons above at {right:?}"
        );
    }
}

/// A page of cards at the size of `short`, with a bar, and at that of `tall`,
/// where it all fits: the cards stand at the same place.
#[track_caller]
fn page_of_cards(run: &Run, cx: &mut TestAppContext, id: &'static str, short: (f32, f32)) {
    run.sized(cx, short.0, short.1);
    run.clear_bar(cx, id, &[color::MAIN]);
    run.cards_in_line(cx);
    run.sized(cx, short.0, 2400.);
    assert!(!run.step(cx, |window, _| common::has_thumb(window, id)));
    run.cards_in_line(cx);
}

#[gpui_kit::test]
fn the_bar_of_the_home_page_is_in_the_margin(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    run.model(cx, |model, cx| model.open(Page::Home, cx));
    page_of_cards(&run, cx, "home-list", (940., 600.));
}

#[gpui_kit::test]
fn the_bar_of_the_schedules_is_in_the_margin(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.model(cx, |model, cx| model.open(Page::Schedule, cx));
    page_of_cards(&run, cx, "schedule-list", (940., 340.));
}

#[gpui_kit::test]
fn the_bar_of_the_app_settings_is_in_the_margin(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.model(cx, |model, cx| model.open(Page::AppSettings, cx));
    page_of_cards(&run, cx, "app-settings-page", (940., 380.));
}

#[gpui_kit::test]
fn the_bar_of_the_parts_of_the_app_settings_stands_beside_them(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.model(cx, |model, cx| model.open(Page::AppSettings, cx));
    run.sized(cx, 940., 260.);
    run.clear_list_bar(cx, sizes::SIDE_WIDTH_APP);
    run.none_when_it_fits(cx, "side-scroll");
}

#[gpui_kit::test]
fn the_bar_of_the_connection_page_is_in_the_margin(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::reach_mockup());
    run.model(cx, |model, cx| model.open(Page::Connection, cx));
    page_of_cards(&run, cx, "reach-cards", (940., 420.));
}

#[gpui_kit::test]
fn the_bar_of_a_job_and_of_its_record_stand_clear(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::downloading_mockup());
    run.model(cx, |model, cx| {
        model.open(Page::AddServer, cx);
        let form = model.add_form().clone();
        form.update(cx, |form, cx| form.set_name("겨울 서버", cx));
    });
    run.model(cx, |model, cx| model.make_demo_server(cx));
    let job = run.backend.jobs_now()[0].id;
    let lines = (1..=50).map(|n| format!("line {n}")).collect();
    run.backend.set_output(job, lines);
    cx.run_until_parked();
    run.click(cx, "설치 기록 보기");
    run.clear_bar(cx, "job-lines", &[color::MAIN, color::CARD]);
    run.sized(cx, 940., 360.);
    // It stands in the card, above the buttons.
    run.clear_bar(cx, "job-view", &[color::CARD]);
}

#[gpui_kit::test]
fn the_bar_of_a_new_server_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::empty_mockup());
    run.model(cx, |model, cx| model.open(Page::AddServer, cx));
    run.sized(cx, 940., 500.);
    run.clear_bar(cx, "add-form", &[color::CARD]);
}

#[gpui_kit::test]
fn the_bars_of_finding_a_modpack_stand_clear(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    run.model(cx, |model, cx| {
        model.open(Page::AddServer, cx);
        model.show_pack_demo(PackDemo::Find, cx);
    });
    run.sized(cx, 940., 420.);
    run.clear_bar(cx, "pack-filters", &[color::CARD]);
    let results = run.clear_bar(cx, "found-list", &[color::MAIN]);
    assert!(results.right() <= px(940.));
}

#[gpui_kit::test]
fn the_bar_of_a_chosen_modpack_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_mockup());
    run.model(cx, |model, cx| {
        model.open(Page::AddServer, cx);
        model.show_pack_demo(PackDemo::Form, cx);
    });
    run.sized(cx, 940., 360.);
    run.clear_bar(cx, "pack-form", &[color::CARD]);
}

#[gpui_kit::test]
fn the_bar_of_received_modpacks_is_in_the_margin(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::pack_web_mockup());
    run.model(cx, |model, cx| {
        model.open(Page::AddServer, cx);
        model.show_pack_demo(PackDemo::Web, cx);
    });
    run.sized(cx, 940., 360.);
    run.clear_bar(cx, "web-list", &[color::MAIN]);
    run.cards_in_line(cx);
}

#[gpui_kit::test]
fn the_bars_of_finding_contents_stand_clear(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::content_mockup());
    run.model(cx, |model, cx| {
        model.set_content_demo(ContentDemo::Find);
        model.open(Page::Content, cx);
    });
    run.sized(cx, 940., 500.);
    run.clear_bar(cx, "found-filters", &[color::CARD]);
    run.clear_bar(cx, "found-list", &[color::MAIN]);
    run.none_when_it_fits(cx, "found-filters");
}

#[gpui_kit::test]
fn the_bar_of_received_files_is_in_the_margin(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::content_web_mockup());
    run.model(cx, |model, cx| {
        model.set_content_demo(ContentDemo::Web);
        model.open(Page::Content, cx);
    });
    run.sized(cx, 940., 360.);
    run.clear_bar(cx, "web-list", &[color::MAIN]);
    run.cards_in_line(cx);
}

#[gpui_kit::test]
fn the_bar_of_the_contents_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::content_mockup());
    run.model(cx, |model, cx| model.open(Page::Content, cx));
    run.sized(cx, 940., 420.);
    let bar = run.clear_bar(cx, "content-card", &[color::CARD]);
    run.clear_of(cx, "content-list", bar);
    run.cards_in_line(cx);
    run.none_when_it_fits(cx, "content-card");
}

#[gpui_kit::test]
fn the_bar_of_the_worlds_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::content_mockup());
    run.model(cx, |model, cx| {
        model.set_content_demo(ContentDemo::Worlds);
        model.open(Page::Content, cx);
    });
    run.sized(cx, 940., 260.);
    let bar = run.clear_bar(cx, "world-card", &[color::CARD]);
    run.clear_of(cx, "world-list", bar);
    run.none_when_it_fits(cx, "world-card");
}

#[gpui_kit::test]
fn the_bar_of_the_users_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::users_mockup());
    run.model(cx, |model, cx| model.open(Page::Users, cx));
    run.sized(cx, 940., 360.);
    let bar = run.clear_bar(cx, "user-card", &[color::CARD]);
    run.clear_of(cx, "user-list", bar);
    run.none_when_it_fits(cx, "user-card");
}

#[gpui_kit::test]
fn the_bar_of_the_files_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.model(cx, |model, cx| model.open(Page::Files, cx));
    run.sized(cx, 940., 360.);
    let bar = run.clear_bar(cx, "file-card", &[color::CARD]);
    run.clear_of(cx, "file-list", bar);
    run.none_when_it_fits(cx, "file-card");
}

#[gpui_kit::test]
fn the_bar_of_the_backups_stands_clear_in_its_card(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::mockup());
    run.model(cx, |model, cx| model.open(Page::Backup, cx));
    run.sized(cx, 940., 500.);
    let bar = run.clear_bar(cx, "backup-list-place", &[color::CARD]);
    run.clear_of(cx, "backup-list", bar);
    run.none_when_it_fits(cx, "backup-list-place");
}

#[gpui_kit::test]
fn the_bars_of_the_settings_of_a_server_stand_clear(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::settings_mockup());
    run.model(cx, |model, cx| model.open(Page::Settings, cx));
    for (view, card) in [
        ("서버 실행", "run-card"),
        ("자주 쓰는 것", "settings-card"),
        ("Paper 전체", "settings-card"),
    ] {
        run.sized(cx, 940., 500.);
        run.click(cx, view);
        run.clear_bar(cx, card, &[color::CARD]);
        run.none_when_it_fits(cx, card);
    }
}

#[gpui_kit::test]
fn the_bar_of_the_sections_of_the_settings_stands_beside_them(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::settings_mockup());
    run.model(cx, |model, cx| model.open(Page::Settings, cx));
    run.sized(cx, 940., 420.);
    run.clear_list_bar(cx, sizes::SIDE_WIDTH);
    run.none_when_it_fits(cx, "side-scroll");
}

#[gpui_kit::test]
fn the_bar_of_what_is_in_a_modpack_stands_clear(cx: &mut TestAppContext) {
    let demo = DemoBackend::pack_mockup();
    demo.set_state("cobble", RunState::Stopped);
    let run = launch(cx, demo);
    run.model(cx, |model, cx| {
        model.select("cobble", cx);
        model.show_pack_demo(PackDemo::Open, cx);
    });
    run.sized(cx, 940., 600.);
    let bar = run.clear_bar(cx, "pack-part", &[color::CARD]);
    run.clear_of(cx, "pack-list", bar);
}

#[gpui_kit::test]
fn the_bar_of_the_kept_files_is_in_the_margin_of_the_window(cx: &mut TestAppContext) {
    let demo = DemoBackend::pack_mockup();
    let places: Vec<PathBuf> = (1..30)
        .map(|n| PathBuf::from(format!("1.8.2/config/cobblemon/{n}.json")))
        .collect();
    let places: Vec<&str> = places.iter().filter_map(|place| place.to_str()).collect();
    demo.set_pack_kept("cobble", &places);
    let run = launch(cx, demo);
    run.model(cx, |model, cx| {
        model.select("cobble", cx);
        model.show_pack_demo(PackDemo::Kept, cx);
    });
    run.sized(cx, 940., 600.);
    run.clear_bar(cx, "pack-kept-list", &[color::CARD]);
    run.lines_end_at(cx, "pack-kept-list", "확인");
}

#[gpui_kit::test]
fn the_bar_of_the_versions_is_in_the_margin_of_the_window(cx: &mut TestAppContext) {
    let demo = DemoBackend::content_mockup();
    demo.set_content_older_versions(6);
    let run = launch(cx, demo);
    run.model(cx, |model, cx| {
        model.set_content_demo(ContentDemo::Versions);
        model.open(Page::Content, cx);
    });
    run.sized(cx, 940., 600.);
    run.clear_bar(cx, "versions", &[color::CARD]);
    run.lines_end_at(cx, "versions", "바꾸기");
}
