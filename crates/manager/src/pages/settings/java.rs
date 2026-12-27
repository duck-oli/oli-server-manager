//! The Java choice of the tab of the start: what is chosen, what is used, and
//! asking a file the user picked for its version.

use gpui_kit::{Context, Div, ParentElement as _, PathPromptOptions, Styled as _, Window};
use mcsm_core::{
    java,
    model::{JavaChoice, JavaVendor, ServerConfig},
};
use mcsm_ui::{
    Surface, select,
    tokens::{StyledText as _, color, text},
};

use super::{
    SettingsPage,
    run::{narrow, note},
};
use crate::{
    messages::{explain, kind_of},
    pages::{subject, vendor_name},
};

const OLD_JAVA_8: &str =
    "Mojang의 Java 8은 2015년 버전이라 보안 수정이 없고 네트워크 사용량을 볼 수 없습니다";

impl SettingsPage {
    /// The user chose one.
    fn set_java(&mut self, choice: JavaChoice, cx: &mut Context<Self>) {
        self.run.asked += 1;
        self.take_java(choice, cx);
    }

    fn take_java(&mut self, choice: JavaChoice, cx: &mut Context<Self>) {
        let Some(config) = self.config(cx) else {
            return;
        };
        self.run.java = (choice != config.java).then_some(choice);
        self.run.java_wrong = None;
        self.changed(cx);
    }

    /// Lets the user pick a `java.exe`, which is only started to ask its
    /// version.
    fn pick_java(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("고르기".into()),
        });
        let backend = self.model.read(cx).backend().clone();
        let visit = self.visit;
        cx.spawn_in(window, async move |page, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            // A file is picked: what was asked before is void, also if its
            // answer came while this was being chosen.
            let Ok(Some(asked)) = page.update(cx, |page, cx| {
                (page.visit == visit).then(|| {
                    page.run.asked += 1;
                    page.run.java_wrong = None;
                    cx.notify();
                    page.run.asked
                })
            }) else {
                return;
            };
            let probed = backend.probe_java(path.clone()).await;
            let _ = page.update(cx, |page, cx| {
                // A newer choice, or another server since.
                if page.run.asked != asked {
                    return;
                }
                let Some(config) = page.config(cx) else {
                    return;
                };
                match probed {
                    Ok(major) if major < config.java_major => {
                        let needed = config.java_major;
                        page.run.java_wrong = Some(format!(
                            "이 서버에는 Java {needed}{} 필요합니다. 고른 파일은 Java {major}입니다",
                            subject(needed)
                        ));
                        cx.notify();
                    }
                    Ok(major) => {
                        page.run.picked = Some((path.clone(), major));
                        // The answer is no action of the user.
                        page.take_java(JavaChoice::Custom { path }, cx);
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot ask a Java its version");
                        let notice = explain(&error);
                        page.run.java_wrong = Some(format!("{} {}", notice.what, notice.fix));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// The choice of the Java, and what there is to know about it.
    pub(super) fn java_control(&self, config: &ServerConfig, cx: &mut Context<Self>) -> Div {
        let default = self
            .model
            .read(cx)
            .settings()
            .map_or(JavaVendor::Mojang, |settings| settings.java_vendor);
        let major = config.java_major;
        let auto = java::resolve(&JavaChoice::Auto, default, major).unwrap_or(default);
        let current = self.run.java.clone().unwrap_or(config.java.clone());

        let mut options = vec![
            format!("자동 ({}, Java {major})", vendor_name(auto)),
            "Mojang".to_string(),
            "Adoptium".to_string(),
        ];
        if let JavaChoice::Custom { path } = &current {
            options.push(match &self.run.picked {
                Some((picked, major)) if picked == path => format!("이 PC의 Java (Java {major})"),
                _ => "이 PC의 Java".to_string(),
            });
        }
        options.push("이 PC의 Java 고르기".to_string());
        let pick = options.len() - 1;
        let selected = match current {
            JavaChoice::Auto => 0,
            JavaChoice::Vendor(JavaVendor::Mojang) => 1,
            JavaChoice::Vendor(JavaVendor::Adoptium) => 2,
            JavaChoice::Custom { .. } => 3,
        };
        let page = cx.entity().downgrade();
        let choice = select("java", "Java", &options, Some(selected), Surface::Card)
            .track_focus(&self.run.java_focus)
            .on_select(move |ix, window, cx| {
                let _ = page.update(cx, |page, cx| match ix {
                    _ if ix == pick => page.pick_java(window, cx),
                    0 => page.set_java(JavaChoice::Auto, cx),
                    1 => page.set_java(JavaChoice::Vendor(JavaVendor::Mojang), cx),
                    2 => page.set_java(JavaChoice::Vendor(JavaVendor::Adoptium), cx),
                    // The file that is picked already.
                    _ => page.run.asked += 1,
                });
            });

        let mut control = narrow().child(choice);
        if let Some(wrong) = &self.run.java_wrong {
            control = control.child(note("java-wrong", wrong.clone()).text_color(color::FAIL));
        }
        match java::resolve(&current, default, major) {
            None => {
                if let JavaChoice::Custom { path } = &current {
                    control = control
                        .child(note("java-path", path.display().to_string()).text(text::CONSOLE));
                }
            }
            Some(vendor) => {
                if vendor == JavaVendor::Mojang && major == 8 {
                    control = control.child(note("java-old", OLD_JAVA_8).text_color(color::WAIT));
                }
                let other = match vendor {
                    JavaVendor::Mojang => JavaVendor::Adoptium,
                    JavaVendor::Adoptium => JavaVendor::Mojang,
                };
                let there = |vendor| self.run.installed.get(&(vendor, major)).copied();
                if there(vendor) == Some(false) {
                    let said = if there(other) == Some(true) {
                        let (other, wanted) = (vendor_name(other), vendor_name(vendor));
                        format!(
                            "지금 설치된 Java는 {other}입니다. {wanted}은 다음에 켤 때 받아서 씁니다. {wanted}에 연결하지 못하면 {other}을 씁니다"
                        )
                    } else {
                        "다음에 켤 때 받아서 씁니다".to_string()
                    };
                    control = control.child(note("java-installed", said));
                }
            }
        }
        control
    }
}
