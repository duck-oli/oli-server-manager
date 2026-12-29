use std::borrow::Cow;

pub use gpui_kit::assets::IconName;
use gpui_kit::{AssetSource, Pixels, Result, Rgba, SharedString, Styled as _, Svg, svg};

gpui_kit::assets::icon_assets!(
    MenuIcons,
    [
        LayoutDashboard,
        Activity,
        Download,
        Check,
        SlidersHorizontal,
        Package,
        Archive,
        CalendarClock,
        Globe,
        Settings,
        Plus,
        PanelLeft,
        Copy,
        CopyPlus,
        RotateCw,
        Power,
        ArrowUp,
        Folder,
        FolderOpen,
        FolderPlus,
        File,
        FileText,
        Upload,
        Link,
        Lock,
        Pencil,
        ArrowLeft,
        Search,
        Trash,
        Eye,
        EyeOff,
        ChevronDown,
        ChevronUp,
        ChevronRight,
        Play,
        Ellipsis,
        MessageSquare,
        Terminal,
        Clock,
        Equal,
        X,
        House,
        Users,
        Undo2,
        Shield,
        LogOut,
        Ban,
        Rocket,
    ]
);

/// The window buttons, drawn in the mockup on a 10×10 grid.
pub(crate) const WINDOW_MINIMIZE: &str = "mcsm/window-minimize.svg";
pub(crate) const WINDOW_MAXIMIZE: &str = "mcsm/window-maximize.svg";
pub(crate) const WINDOW_RESTORE: &str = "mcsm/window-restore.svg";
pub(crate) const WINDOW_CLOSE: &str = "mcsm/window-close.svg";

const WINDOW_ICONS: [(&str, &[u8]); 4] = [
    (
        WINDOW_MINIMIZE,
        include_bytes!("../assets/icons/window-minimize.svg"),
    ),
    (
        WINDOW_MAXIMIZE,
        include_bytes!("../assets/icons/window-maximize.svg"),
    ),
    (
        WINDOW_RESTORE,
        include_bytes!("../assets/icons/window-restore.svg"),
    ),
    (
        WINDOW_CLOSE,
        include_bytes!("../assets/icons/window-close.svg"),
    ),
];

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, data)) = WINDOW_ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(data)));
        }
        match MenuIcons.load(path)? {
            Some(data) => Ok(Some(thinner(&data))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut names = MenuIcons.list(path)?;
        names.extend(
            WINDOW_ICONS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::new_static(name)),
        );
        for name in gpui_kit::assets::Assets.list(path)? {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }
}

/// Lucide draws lines 2 wide; `DESIGN.md` asks for 1.75.
fn thinner(svg: &[u8]) -> Cow<'static, [u8]> {
    let text = String::from_utf8_lossy(svg);
    Cow::Owned(
        text.replace(r#"stroke-width="2""#, r#"stroke-width="1.75""#)
            .into_bytes(),
    )
}

/// The icons of `gpui-kit` and the app's own.
pub fn assets() -> impl AssetSource {
    Assets
}

pub fn icon(name: IconName, size: Pixels, color: Rgba) -> Svg {
    svg_icon(name.path(), size, color)
}

pub(crate) fn svg_icon(path: impl Into<SharedString>, size: Pixels, color: Rgba) -> Svg {
    svg().path(path).size(size).flex_none().text_color(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_have_the_line_width_of_the_design() {
        for name in [IconName::Package, IconName::Trash, IconName::ChevronDown] {
            let data = assets().load(&name.path()).unwrap().unwrap();
            let text = String::from_utf8(data.into_owned()).unwrap();
            assert!(text.contains(r#"stroke-width="1.75""#), "{text}");
        }
    }

    #[test]
    fn window_icons_are_there() {
        for (path, _) in WINDOW_ICONS {
            assert!(assets().load(path).unwrap().is_some());
            assert!(assets().list("mcsm/").unwrap().contains(&path.into()));
        }
    }
}
