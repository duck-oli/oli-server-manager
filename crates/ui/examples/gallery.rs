//! Every control in one window, laid out like the mockup, to look at.

use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, prelude::FluentBuilder as _, px, size,
};
use mcsm_ui::{
    Badge, BtnStyle, CurveMark, Dot, IconName, InputState, Past, Pointing, RingState, Scale,
    SideItem, SideMark, SideRow, SliderState, Surface, TabItem, WARN_AT, WindowButtons, assets,
    breadcrumb, button, card,
    controls::label,
    icon_button, nav_item, nav_menu, number_input, popover, progress_bar, progress_ring,
    radio_rows, segmented, select, side_list, slider, split_bar, status_dot, switch, tabs,
    text_input, title_bar, toast,
    tokens::{StyledText as _, color, radius, size as sizes, text},
    usage_curve, window_options,
};

struct Gallery {
    folded: bool,
    page: usize,
    usage: usize,
    tab: usize,
    section: usize,
    close: usize,
    whitelist: bool,
    difficulty: usize,
    port: Entity<InputState>,
    wrong_port: Entity<InputState>,
    find: Entity<InputState>,
    command: Entity<InputState>,
    memory: Entity<SliderState>,
    ago: Option<f64>,
}

impl Gallery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |value: &'static str, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(placeholder)
            })
        };
        Self {
            folded: false,
            page: 0,
            usage: 0,
            tab: 1,
            section: 0,
            close: 0,
            whitelist: true,
            difficulty: 1,
            port: input("25565", ""),
            wrong_port: input("99999", ""),
            find: input("", "설정 찾기"),
            command: input("", "명령어 입력 (예: say 안녕하세요)"),
            memory: cx.new(|_| {
                SliderState::new()
                    .min(2.)
                    .max(16.)
                    .step(1.)
                    .default_value(6.)
            }),
            ago: None,
        }
    }

    fn rail(&self) -> impl IntoElement + use<> {
        let servers = [
            ("참", Dot::Run, true),
            ("모", Dot::Off, false),
            ("건", Dot::Wait, false),
        ];
        div()
            .w(sizes::RAIL)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .pt_2()
            .pb_4()
            .children(
                servers
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (letter, dot, on))| {
                        div()
                            .relative()
                            .size(sizes::ICON_BUTTON_LARGE)
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(radius::SERVER)
                            .bg(color::SERVER_TILES[ix])
                            .text(text::SERVER_NAME)
                            .text_color(color::NAV)
                            .child(letter)
                            .when(on, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .left((sizes::ICON_BUTTON_LARGE - sizes::RAIL) / 2.)
                                        .top((sizes::ICON_BUTTON_LARGE - sizes::RAIL_MARK.1) / 2.)
                                        .w(sizes::RAIL_MARK.0)
                                        .h(sizes::RAIL_MARK.1)
                                        .rounded_r(radius::RAIL_MARK)
                                        .bg(color::TEXT),
                                )
                            })
                            .child(
                                div()
                                    .absolute()
                                    .right(px(-5.))
                                    .bottom(px(-5.))
                                    .p(px(3.))
                                    .rounded(radius::ROUND)
                                    .bg(color::RAIL)
                                    .child(status_dot(dot)),
                            )
                    }),
            )
            .child(icon_button("add", IconName::Plus, "서버 추가").large())
            .child(div().flex_1())
            .child(
                popover(
                    "downloads",
                    progress_ring(
                        RingState::Fraction(0.62),
                        IconName::Download,
                        "받는 중".into(),
                    ),
                    |_, _| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(label("다운로드", text::HEADING, color::TEXT))
                            .child(label("겨울 서버", text::LABEL, color::TEXT))
                            .child(progress_bar(0.62, "33 / 53 MB".into()).on_raised())
                    },
                )
                .width(sizes::DOWNLOADS)
                .anchor(gpui_kit::Anchor::LeftCenter),
            )
            .child(
                progress_ring(RingState::Unknown, IconName::Download, "준비 중".into())
                    .id("unknown"),
            )
            .child(
                progress_ring(RingState::Idle, IconName::Download, "다 받음".into())
                    .id("done")
                    .dot(Some(Dot::New)),
            )
            .child(icon_button("settings", IconName::Settings, "구동기 설정").large())
    }

    fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let folded = self.folded;
        let items = [
            (IconName::LayoutDashboard, "현황", None),
            (IconName::Activity, "성능", None),
            (IconName::Folder, "파일", None),
            (IconName::SlidersHorizontal, "설정", None),
            (IconName::Package, "콘텐츠", Some(Badge::New(3))),
            (IconName::Archive, "백업", None),
            (IconName::CalendarClock, "예약", Some(Badge::Count(2))),
            (IconName::Globe, "연결", None),
        ];
        let mut menu = nav_menu("menu", folded).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .min_h(px(42.))
                .mb_4()
                .when(folded, |this| this.justify_center())
                .when(!folded, |this| {
                    this.pl(px(10.)).pr_1().child(
                        div()
                            .min_w_0()
                            .child(label("참나무 마을", text::SERVER_NAME, color::TEXT))
                            .child(label("Paper 26.4.1", text::CAPTION, color::DIM)),
                    )
                })
                .child(
                    icon_button("fold", IconName::PanelLeft, "메뉴 접기")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.folded = !this.folded;
                            cx.notify();
                        })),
                ),
        );
        for (ix, (icon, name, badge)) in items.into_iter().enumerate() {
            if ix == 4 {
                menu = menu.child(div().h(sizes::NAV_GROUP_GAP).flex_none());
            }
            menu = menu.child(
                nav_item(("item", ix), icon, name, ix == self.page, badge, folded).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.page = ix;
                        cx.notify();
                    }),
                ),
            );
        }
        menu
    }

    fn header(&self) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(label("현황", text::TITLE, color::TEXT))
            .child(
                div()
                    .ml_1p5()
                    .mr_auto()
                    .h(sizes::CONTROL_SMALL)
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(radius::CONTROL)
                    .bg(color::CARD)
                    .text(text::BODY)
                    .child(status_dot(Dot::Run))
                    .child("켜짐, 3시간 12분째"),
            )
            .child(button("copy", "주소 복사", BtnStyle::Secondary).icon(IconName::Copy))
            .child(button("restart", "다시 시작", BtnStyle::Secondary).icon(IconName::RotateCw))
            .child(button("stop", "끄기", BtnStyle::Secondary).icon(IconName::Power))
    }

    fn left(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = |name: &'static str, help: &'static str, control: gpui_kit::AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_4()
                .min_h(px(48.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(label(name, text::LABEL, color::TEXT))
                        .child(label(help, text::CAPTION, color::DIM)),
                )
                .child(div().w(px(150.)).flex().justify_end().child(control))
        };
        let this = cx.entity();
        let (to_usage, to_switch, to_level) = (this.clone(), this.clone(), this);
        card()
            .flex_1()
            .p_4()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(label("23%", text::NUMBER, color::TEXT).tabular())
                    .child(
                        segmented("usage", &["CPU", "메모리"], self.usage).on_select(
                            move |ix, _, cx| {
                                to_usage.update(cx, |this, cx| {
                                    this.usage = ix;
                                    cx.notify();
                                })
                            },
                        ),
                    ),
            )
            .child(row(
                "포트",
                "접속할 때 쓰는 번호",
                number_input(&self.port, "포트", Surface::Card).into_any_element(),
            ))
            .child(row(
                "난이도",
                "difficulty",
                select(
                    "difficulty",
                    "난이도",
                    &["평화로움", "쉬움", "보통", "어려움"],
                    Some(self.difficulty),
                    Surface::Card,
                )
                .on_select(move |ix, _, cx| {
                    to_level.update(cx, |this, cx| {
                        this.difficulty = ix;
                        cx.notify();
                    })
                })
                .into_any_element(),
            ))
            .child(row(
                "허용한 사람만 접속",
                "화이트리스트",
                switch("whitelist", "허용한 사람만 접속", self.whitelist)
                    .on_change(move |on, _, cx| {
                        to_switch.update(cx, |this, cx| {
                            this.whitelist = on;
                            cx.notify();
                        })
                    })
                    .into_any_element(),
            ))
            .child(row(
                "정품 확인",
                "online-mode",
                switch("online", "정품 확인", false).into_any_element(),
            ))
            .child(row(
                "메모리",
                "6 GB",
                slider(&self.memory, "메모리").into_any_element(),
            ))
            .child(row(
                "잘못된 포트",
                "server-port",
                number_input(&self.wrong_port, "잘못된 포트", Surface::Card)
                    .invalid("65535까지 쓸 수 있습니다")
                    .into_any_element(),
            ))
            .child(text_input(&self.command, "서버 명령어", Surface::Card).mono())
    }

    fn right(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        const MB: u64 = 1024 * 1024;
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(sizes::CARD_GAP)
            .child(breadcrumb(
                "path",
                &["참나무 마을".into(), "plugins".into(), "Essentials".into()],
            ))
            .child(
                card()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(label("접속자", text::HEADING, color::TEXT))
                            .child(label("4 / 20", text::BODY, color::DIM).tabular()),
                    )
                    .child(progress_bar(0.2, "접속자 4 / 20".into()))
                    .child(div().h_1())
                    .child(split_bar(&[
                        (1945 * MB, "월드".into()),
                        (310 * MB, "서버 파일".into()),
                        (120 * MB, "플러그인".into()),
                        (85 * MB, "기록".into()),
                    ])),
            )
            .child(
                card().p_4().child(
                    radio_rows(
                        "close",
                        &[
                            (
                                "백그라운드에서 계속 실행",
                                "창만 닫히고 서버는 계속 켜져 있습니다",
                            ),
                            (
                                "서버도 함께 끄기",
                                "월드를 저장하고 서버를 모두 끈 뒤 끝냅니다",
                            ),
                        ],
                        self.close,
                    )
                    .on_select(move |ix, _, cx| {
                        this.update(cx, |this, cx| {
                            this.close = ix;
                            cx.notify();
                        })
                    }),
                ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("save", "저장", BtnStyle::Primary).on_click(|_, window, cx| {
                            toast("저장했습니다")
                                .action("되돌리기", |_, _| {})
                                .show(window, cx);
                        }),
                    )
                    .child(button("saved", "저장", BtnStyle::Primary).disabled(true))
                    .child(
                        button("delete", "지우기", BtnStyle::Danger)
                            .icon(IconName::Trash)
                            .on_click(|_, window, cx| {
                                mcsm_ui::dialog("겨울 서버를 지울까요?")
                                    .text("월드와 설정이 모두 지워집니다. 되돌릴 수 없습니다.")
                                    .action("서버 지우기", BtnStyle::Danger, |_, _| true)
                                    .open(window, cx);
                            }),
                    ),
            )
    }
}

/// The CPU values of the mockup.
fn mockup_cpu() -> [f32; 60] {
    let mut values = std::array::from_fn(|i| {
        let mut value = 15. + (i as f32 / 5.).sin() * 5. + ((i * 7) % 5) as f32 * 2.2;
        if i >= 8 {
            value += 4.;
        }
        if (20..24).contains(&i) {
            value += 20.;
        }
        value
    });
    values[38..43].copy_from_slice(&[58., 84., 92., 80., 46.]);
    values[59] = 23.;
    values
}

impl Gallery {
    /// The curves: with the values of the mockup, with gaps, and two on a
    /// scale without a fixed top.
    fn curves(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let cpu = mockup_cpu();
        let memory: [f32; 60] = std::array::from_fn(|i| 38. + i as f32 / 5. + ((i * 3) % 7) as f32);
        let mut gaps = cpu.map(Some);
        gaps[12..18].fill(None);
        gaps[15] = Some(30.);
        gaps[25] = Some(f32::NAN);
        gaps[41] = None;
        gaps[47..50].copy_from_slice(&[Some(140.), Some(90.), Some(20.)]);
        gaps[50..52].copy_from_slice(&[Some(88.), Some(30.)]);
        gaps[56..].fill(None);
        let sent: [f32; 60] = std::array::from_fn(|i| {
            0.2 + ((i as f32 / 3.).sin() * 0.5).max(0.) + 0.02 * (i % 4) as f32
        });
        let received = sent.map(|value| Some(value * 0.3 + 0.05));

        let mark = |ix: usize, label: &'static str| CurveMark {
            at: ix as f64 * mcsm_ui::usage_curve::SPAN / 59.,
            label: label.into(),
        };
        let marks = vec![
            mark(8, "민들레 접속"),
            mark(20, "도토리 접속"),
            mark(37, "솔방울 접속"),
            mark(39, "자동 백업"),
            mark(58, "이끼돌 접속"),
        ];
        let this = cx.entity();
        let on_hover = move |ago, _: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| {
                this.ago = ago;
                cx.notify();
            })
        };
        let past = Past::from(cpu.map(Some));
        let pointed = self.ago.map(|ago| past.pointing(ago));
        let number = match pointed {
            Some(Pointing {
                ago,
                point: Some(point),
            }) if ago > 0. => {
                let secs = ago.round() as u32;
                let ago = match (secs / 60, secs % 60) {
                    (0, secs) => format!("{secs}초 전"),
                    (mins, 0) => format!("{mins}분 전"),
                    (mins, secs) => format!("{mins}분 {secs}초 전"),
                };
                format!("{:.0}%, {ago}", cpu[point])
            }
            _ => "23%, 최근 5분".into(),
        };
        let titled = |title: gpui_kit::SharedString, curve: mcsm_ui::usage_curve::UsageCurve| {
            card()
                .flex_1()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(label(title, text::HEADING, color::TEXT))
                .child(curve)
        };
        let row = || div().flex().gap(sizes::CARD_GAP);
        div()
            .flex()
            .flex_col()
            .gap(sizes::CARD_GAP)
            .child(row().child(titled(
                number.into(),
                usage_curve("cpu", past, Some(WARN_AT), marks).on_hover(on_hover),
            )))
            .child(
                row()
                    .child(titled(
                        "중간이 끊긴 값".into(),
                        usage_curve("gaps", gaps, Some(WARN_AT), vec![]),
                    ))
                    .child(titled(
                        "메모리".into(),
                        usage_curve("memory", memory.map(Some), None, vec![]),
                    )),
            )
            .child(
                row()
                    .child(titled(
                        "네트워크".into(),
                        usage_curve("net", sent.map(Some), None, vec![])
                            .second(received)
                            .scale(Scale::Auto { min_top: 1. }),
                    ))
                    .child(titled(
                        "계속 높음".into(),
                        usage_curve(
                            "high",
                            cpu.map(|v| Some(v / 5. + 78.)),
                            Some(WARN_AT),
                            vec![],
                        ),
                    )),
            )
    }
}

impl Gallery {
    /// The list at the left of the settings pages, with a heading and both marks.
    fn sections(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let item = |title: &'static str| SideRow::Item(SideItem::new(title));
        let rows = [
            item("자주 쓰는 것"),
            item("서버 실행"),
            SideRow::Item(SideItem::new("접속과 보안").marked(Some(SideMark::Wrong))),
            item("월드"),
            item("몹과 플레이"),
            item("성능"),
            SideRow::Item(SideItem::new("고급").marked(Some(SideMark::News))),
            SideRow::Heading("서버 파일".into()),
            SideRow::Item(SideItem::new("Paper 전체").tooltip("config/paper-global.yml")),
            SideRow::Item(SideItem::new("Bukkit").tooltip("bukkit.yml")),
        ];
        let this = cx.entity();
        div()
            .w(sizes::SIDE_WIDTH)
            .h_full()
            .pb(sizes::PAGE_PAD_BOTTOM)
            .flex()
            .flex_col()
            .child(
                side_list("sections", &rows, self.section)
                    .name("설정 분류")
                    .on_select(move |ix, _, cx| {
                        this.update(cx, |this, cx| {
                            this.section = ix;
                            cx.notify();
                        })
                    }),
            )
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files = [
            TabItem::new("서버 실행"),
            TabItem::new("게임").tooltip("server.properties"),
            TabItem::new("Paper 전체").tooltip("config/paper-global.yml"),
            TabItem::new("Paper 월드").tooltip("config/paper-world-defaults.yml"),
        ];
        let this = cx.entity();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::RAIL)
            .text(text::BODY)
            .text_color(color::TEXT)
            .child(title_bar("부품 모음".into(), WindowButtons::All, window))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.rail())
                    .child(self.menu(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(color::MAIN)
                            .px_6()
                            .pt_5()
                            .flex()
                            .flex_col()
                            .gap(sizes::CARD_GAP)
                            .child(self.header())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(tabs("files", &files, self.tab).on_select(
                                        move |ix, _, cx| {
                                            this.update(cx, |this, cx| {
                                                this.tab = ix;
                                                cx.notify();
                                            })
                                        },
                                    ))
                                    .child(
                                        div().w(px(190.)).flex_none().child(
                                            text_input(&self.find, "설정 찾기", Surface::Main)
                                                .icon(IconName::Search),
                                        ),
                                    ),
                            )
                            // "성능" and "설정" in the menu.
                            .child(if self.page == 1 {
                                self.curves(cx).into_any_element()
                            } else if self.page == 3 {
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .child(self.sections(cx))
                                    .into_any_element()
                            } else {
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(sizes::CARD_GAP)
                                    .child(self.left(cx))
                                    .child(self.right(cx))
                                    .into_any_element()
                            }),
                    ),
            )
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(assets())
        .run(|cx: &mut App| {
            mcsm_ui::init(cx);
            let bounds = Bounds::centered(None, size(sizes::WINDOW.0, sizes::WINDOW.1), cx);
            let min = size(sizes::WINDOW_MIN.0, sizes::WINDOW_MIN.1);
            gpui_kit::open_window(window_options(bounds, Some(min)), cx, |window, cx| {
                cx.new(|cx| Gallery::new(window, cx))
            })
            .detach();
            cx.on_window_closed(|cx, _| cx.quit()).detach();
        });
}
