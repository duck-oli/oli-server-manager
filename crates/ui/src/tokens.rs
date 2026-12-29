//! Every color, size, corner and text style of `DESIGN.md`. A test compares
//! the colors with the document.

use gpui_kit::{FontFeatures, FontWeight, Pixels, Styled, px};

pub mod color {
    use gpui_kit::Rgba;

    const fn hex(value: u32) -> Rgba {
        const fn part(value: u32, shift: u32) -> f32 {
            ((value >> shift) & 0xFF) as f32 / 255.
        }
        Rgba {
            r: part(value, 16),
            g: part(value, 8),
            b: part(value, 0),
            a: 1.,
        }
    }

    const fn fade(color: Rgba, alpha: f32) -> Rgba {
        Rgba { a: alpha, ..color }
    }

    macro_rules! colors {
        ($($(#[$doc:meta])* $name:ident $text:literal $value:literal;)*) => {
            $($(#[$doc])* pub const $name: Rgba = hex($value);)*
            /// The color table of `DESIGN.md`: name and value.
            pub const ALL: &[(&str, Rgba)] = &[$(($text, $name)),*];
        };
    }

    colors! {
        /// Page, and fields inside a card.
        MAIN "main" 0x101113;
        /// The menu.
        NAV "nav" 0x1B1C1F;
        /// Cards, and fields directly on the page.
        CARD "card" 0x1E1F23;
        /// Title bar and server rail.
        RAIL "rail" 0x27282C;
        /// Selected menu item, secondary button, empty part of a bar, popups.
        RAISED "raised" 0x313238;
        /// One step above `RAISED`.
        OVER "over" 0x3D3E45;
        TEXT "text" 0xF3F3F4;
        /// Secondary text. Not on `OVER`.
        DIM "dim" 0xA0A1A8;
        /// Only for text that may be missed. Not on `RAISED` or `OVER`.
        FAINT "faint" 0x8F9098;
        ACCENT "accent" 0x3D5FF0;
        /// Curves, bars, sliders and the keyboard focus mark.
        BAR "bar" 0x5B7BFF;
        /// Second piece of a split bar.
        BAR_2 "bar-2" 0x8FA3F5;
        /// Fourth piece of a split bar. Never text.
        MUTE "mute" 0x62646D;
        RUN "run" 0x7FDB92;
        WAIT "wait" 0xF0B45A;
        FAIL "fail" 0xFF8A80;
        /// Under a delete button and under a wrong value.
        FAIL_BG "fail-bg" 0x3C2225;
        /// The window's close button under the mouse.
        CLOSE "close" 0xC42B1C;
    }

    /// `ACCENT` under the mouse.
    pub const ACCENT_HOVER: Rgba = hex(0x3352DB);
    /// Text and marks on `ACCENT` and `CLOSE`.
    pub const ON_ACCENT: Rgba = hex(0xFFFFFF);
    /// A text field that has the cursor.
    pub const FIELD_FOCUS: Rgba = RAIL;
    /// Laid over the window behind a dialog.
    pub const BACKDROP: Rgba = fade(MAIN, 0.7);
    /// Selected text.
    pub const SELECTION: Rgba = fade(BAR, 0.4);
    pub const CLEAR: Rgba = fade(MAIN, 0.);

    /// The empty part of a ring drawn in `front`, on a button.
    pub const fn track(front: Rgba) -> Rgba {
        fade(front, 0.3)
    }

    /// Server icons, in the order the servers were made. Letters on them are
    /// `NAV`.
    pub const SERVER_TILES: [Rgba; 5] = [
        hex(0xF5E08E),
        hex(0xB9C9FF),
        hex(0xF3B8A5),
        hex(0xBFE3C6),
        hex(0xDCC6F2),
    ];

    /// The one of these that a name has: the same for the same name, whatever else is
    /// beside it, and in both apps.
    pub fn tile_of(name: &str) -> Rgba {
        let sum = name.bytes().fold(0usize, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(byte.into())
        });
        SERVER_TILES[sum % SERVER_TILES.len()]
    }

    /// Pieces of a split bar, largest first.
    pub const SPLIT: [Rgba; 5] = [BAR, BAR_2, DIM, MUTE, OVER];
}

pub mod radius {
    use super::{Pixels, px};

    /// The window, unless it is maximized.
    pub const WINDOW: Pixels = px(8.);
    /// Cards, popups and dialogs.
    pub const CARD: Pixels = px(14.);
    /// The menu's top left corner.
    pub const NAV: Pixels = px(12.);
    pub const SERVER: Pixels = px(12.);
    /// Buttons, menu items and fields.
    pub const CONTROL: Pixels = px(9.);
    /// Badges, faces, and small parts inside a control.
    pub const BADGE: Pixels = px(6.);
    pub const BAR: Pixels = px(3.);
    /// A button inside a line of a popup.
    pub const TINY: Pixels = px(7.);
    pub const SPLIT: Pixels = px(5.);
    /// A choice among many, such as the kinds of server.
    pub const CHIP: Pixels = px(8.);
    /// The right side of the mark at the edge of the rail.
    pub const RAIL_MARK: Pixels = px(4.);
    /// An open folder of the row of servers, a server in a closed one, and the
    /// bar that says where a dragged one would go.
    pub const FOLDER: Pixels = px(15.);
    pub const FOLDER_MINI: Pixels = px(4.);
    pub const DROP_BAR: Pixels = px(2.);
    /// More than half of anything: a circle or a pill.
    pub const ROUND: Pixels = px(999.);
}

pub mod size {
    use super::{Pixels, px};

    /// What `gpui-kit` calls 1rem.
    pub const REM: Pixels = px(16.);

    pub const WINDOW: (Pixels, Pixels) = (px(1100.), px(720.));
    pub const WINDOW_MIN: (Pixels, Pixels) = (px(940.), px(600.));

    pub const TITLE_BAR: Pixels = px(36.);
    pub const TITLE_BAR_PAD: Pixels = px(16.);
    pub const WINDOW_BUTTON: Pixels = px(46.);
    pub const WINDOW_ICON: Pixels = px(10.);

    pub const RAIL: Pixels = px(64.);
    /// The mark of the chosen server, at the left edge of the rail.
    pub const RAIL_MARK: (Pixels, Pixels) = (px(4.), px(24.));
    pub const NAV: Pixels = px(212.);
    pub const NAV_FOLDED: Pixels = px(64.);
    pub const NAV_PAD_X: Pixels = px(12.);
    pub const NAV_PAD_Y: Pixels = px(16.);
    pub const NAV_ITEM_GAP: Pixels = px(3.);
    /// Between the two groups of the menu.
    pub const NAV_GROUP_GAP: Pixels = px(14.);
    pub const NAV_ITEM: Pixels = px(38.);
    /// Centers the icon when the menu is folded, so that it does not move.
    pub const NAV_ITEM_PAD: Pixels = px(11.);
    pub const NAV_ICON_GAP: Pixels = px(11.);
    pub const NAV_DOT_TOP: Pixels = px(6.);
    pub const NAV_DOT_RIGHT: Pixels = px(7.);

    pub const NAV_ICON: Pixels = px(18.);
    pub const ICON: Pixels = px(16.);
    pub const DOT: Pixels = px(8.);

    /// Buttons and fields.
    pub const CONTROL: Pixels = px(36.);
    pub const CONTROL_PAD: Pixels = px(14.);
    pub const CONTROL_GAP: Pixels = px(8.);
    /// Buttons inside a notice, and choices side by side.
    pub const CONTROL_SMALL: Pixels = px(28.);
    pub const CONTROL_SMALL_PAD: Pixels = px(12.);
    pub const FIELD_PAD: Pixels = px(12.);
    pub const FIELD_ERROR_GAP: Pixels = px(4.);
    /// A field for a number such as a port.
    pub const NUMBER_FIELD: Pixels = px(96.);
    /// The big button of the launcher: how high, and how wide it is at least.
    pub const LAUNCHER_BUTTON: Pixels = px(44.);
    pub const LAUNCHER_BUTTON_WIDTH: Pixels = px(128.);
    /// The one line of the launcher that says what stands in the way.
    pub const LAUNCHER_LINE: Pixels = px(52.);
    /// The words over what the server has in its lists, and over what the friend put in,
    /// with the room above.
    pub const LAUNCHER_GROUP: Pixels = px(26.);
    pub const LAUNCHER_GROUP_ABOVE: Pixels = px(8.);
    pub const LAUNCHER_GROUP_OWN: Pixels = px(32.);
    /// The button in a line of its home, whatever it says.
    pub const LAUNCHER_ROW_BUTTON: Pixels = px(84.);
    /// The game's own words, in their window.
    pub const LAUNCHER_LOG: Pixels = px(320.);
    /// Icon buttons: in a row, next to the menu title, on the rail.
    pub const ICON_BUTTON: Pixels = px(36.);
    pub const ICON_BUTTON_SMALL: Pixels = px(30.);
    pub const ICON_BUTTON_LARGE: Pixels = px(42.);
    /// Cancel in the list of downloads.
    pub const ICON_BUTTON_TINY: Pixels = px(26.);

    /// The server rail: around its contents, between the tiles of its row,
    /// between that row and home above and adding below, and between the two
    /// buttons at the bottom.
    pub const RAIL_PAD_TOP: Pixels = px(8.);
    pub const RAIL_PAD_BOTTOM: Pixels = px(14.);
    pub const RAIL_GAP: Pixels = px(10.);
    pub const RAIL_HOME_BELOW: Pixels = px(14.);
    pub const RAIL_ADD_ABOVE: Pixels = px(12.);
    pub const RAIL_FOOT_GAP: Pixels = px(6.);
    /// A server in the rail.
    pub const SERVER_TILE: Pixels = px(42.);
    /// Its state, on a ring of the rail's color, this far past the corner.
    pub const SERVER_DOT: Pixels = px(10.);
    pub const SERVER_DOT_RING: Pixels = px(3.);
    pub const SERVER_DOT_PAST: Pixels = px(3.);
    /// An open folder of the row: around what is in it, between them, and the
    /// height of its head.
    pub const FOLDER_PAD: Pixels = px(3.);
    pub const FOLDER_PAD_BOTTOM: Pixels = px(5.);
    pub const FOLDER_GAP: Pixels = px(8.);
    pub const FOLDER_HEAD: Pixels = px(34.);
    /// The servers on the tile of a closed folder, two in a line.
    pub const FOLDER_MINI: Pixels = px(15.);
    pub const FOLDER_MINI_GAP: Pixels = px(3.);
    /// While something of the row is dragged: the bar that says where it would
    /// go, this far above or below a tile, and the line around the tile it
    /// would go into.
    pub const DROP_BAR: (Pixels, Pixels) = (px(40.), px(3.));
    pub const DROP_BAR_ABOVE: Pixels = px(6.);
    pub const DROP_BAR_BELOW: Pixels = px(3.);
    pub const DROP_LINE: Pixels = px(2.);
    pub const DROP_GAP: Pixels = px(3.);
    /// How far the mouse moves before it drags, how far from the row a drop
    /// still counts, and how near an end of the row it scrolls, by this much
    /// each time.
    pub const DRAG_START: Pixels = px(6.);
    pub const DRAG_GIVE_UP: Pixels = px(90.);
    pub const DRAG_SCROLL_NEAR: Pixels = px(24.);
    pub const DRAG_SCROLL_STEP: Pixels = px(8.);

    /// The server name and fold button above the menu, and the room below.
    pub const NAV_HEAD: Pixels = px(42.);
    pub const NAV_HEAD_BELOW: Pixels = px(16.);
    pub const NAV_HEAD_PAD_LEFT: Pixels = px(10.);
    pub const NAV_HEAD_PAD_RIGHT: Pixels = px(4.);

    pub const PAGE_PAD_TOP: Pixels = px(20.);
    pub const PAGE_PAD_X: Pixels = px(24.);
    pub const PAGE_PAD_BOTTOM: Pixels = px(24.);
    /// Between the title and the buttons of a page, and below both.
    pub const HEADER_GAP: Pixels = px(16.);
    pub const HEADER_BELOW: Pixels = px(18.);
    pub const TITLE_GAP: Pixels = px(14.);
    pub const CHIP: Pixels = px(28.);
    pub const CHIP_PAD: Pixels = px(10.);
    pub const CHIP_GAP: Pixels = px(8.);
    pub const ACTIONS_GAP: Pixels = px(8.);

    pub const BADGE_MIN: Pixels = px(22.);
    pub const BADGE_PAD_X: Pixels = px(6.);
    pub const BADGE_PAD_Y: Pixels = px(1.);

    pub const SEGMENTED_PAD: Pixels = px(3.);
    pub const SEGMENTED_GAP: Pixels = px(2.);

    pub const TAB: Pixels = px(34.);
    pub const TAB_PAD: Pixels = px(13.);
    pub const TAB_GAP: Pixels = px(4.);
    pub const TAB_BADGE_GAP: Pixels = px(7.);

    /// The list at the left of the settings pages: how wide it is on a server's
    /// page and on the app's, a line of it, the room at the sides of a line,
    /// between two, and above and below a small heading.
    pub const SIDE_WIDTH: Pixels = px(168.);
    pub const SIDE_WIDTH_APP: Pixels = px(200.);
    pub const SIDE_ROW: Pixels = px(34.);
    pub const SIDE_PAD_X: Pixels = px(12.);
    pub const SIDE_GAP: Pixels = px(2.);
    pub const SIDE_HEADING_ABOVE: Pixels = px(16.);
    pub const SIDE_HEADING_BELOW: Pixels = px(4.);
    /// Between that list and what stands beside it.
    pub const SIDE_BESIDE: Pixels = px(16.);

    pub const CHECKBOX: Pixels = px(18.);
    pub const CHECK_ICON: Pixels = px(12.);
    pub const CHECK_GAP: Pixels = px(8.);
    pub const CHECK_PAD: Pixels = px(9.);
    /// The box stands beside the first line of what is written.
    pub const CHECK_TOP: Pixels = px(1.);

    pub const RADIO: Pixels = px(16.);
    pub const RADIO_DOT: Pixels = px(6.);
    pub const RADIO_TOP: Pixels = px(3.);
    pub const RADIO_ROW_GAP: Pixels = px(8.);
    pub const RADIO_ROW_PAD_X: Pixels = px(14.);
    pub const RADIO_ROW_PAD_Y: Pixels = px(11.);
    pub const RADIO_TEXT_GAP: Pixels = px(12.);

    pub const CRUMB_PAD_X: Pixels = px(8.);
    pub const CRUMB_PAD_Y: Pixels = px(4.);
    pub const CRUMB_GAP: Pixels = px(2.);

    pub const SWITCH_WIDTH: Pixels = px(40.);
    pub const SWITCH_HEIGHT: Pixels = px(24.);
    pub const SWITCH_THUMB: Pixels = px(16.);
    pub const SWITCH_INSET: Pixels = px(4.);
    pub const SLIDER_HEIGHT: Pixels = px(24.);
    pub const SLIDER_THUMB: Pixels = px(16.);

    /// Progress, players and slider tracks.
    pub const BAR: Pixels = px(6.);
    pub const SPLIT: Pixels = px(10.);
    pub const SPLIT_GAP: Pixels = px(2.);
    pub const SPLIT_MIN: Pixels = px(3.);
    pub const SPLIT_LIST_TOP: Pixels = px(12.);
    pub const SPLIT_LIST_GAP: Pixels = px(5.);
    /// The same list where there is little height.
    pub const SPLIT_LIST_TOP_COMPACT: Pixels = px(8.);
    pub const SPLIT_LIST_GAP_COMPACT: Pixels = px(2.);

    pub const RING: Pixels = px(34.);
    pub const RING_LINE: Pixels = px(2.5);
    pub const RING_DOT_INSET: Pixels = px(4.);
    /// The small ring that turns: in a button in place of its icon, or beside one
    /// while it waits.
    pub const SPINNER: Pixels = px(16.);
    pub const SPINNER_LINE: Pixels = px(2.);
    /// The ring on a button that has no sign whose place it could take, and
    /// between it and the words. It is paid for from the sides of the button,
    /// which keeps its width.
    pub const BUTTON_RING: Pixels = px(12.);
    pub const BUTTON_RING_GAP: Pixels = px(4.);

    /// A line in the list of files, and the room in it: at its ends, between
    /// its columns, and between a name and what is said next to it.
    pub const FILE_ROW: Pixels = px(40.);
    pub const FILE_PAD_X: Pixels = px(12.);
    pub const FILE_GAP: Pixels = px(12.);
    pub const FILE_NAME_GAP: Pixels = px(10.);
    /// Its columns for the icon, the size, the time and the buttons.
    pub const FILE_ICON: Pixels = px(20.);
    pub const FILE_SIZE: Pixels = px(90.);
    pub const FILE_TIME: Pixels = px(130.);
    pub const FILE_ACTIONS: Pixels = px(72.);
    pub const FILE_ACTIONS_GAP: Pixels = px(2.);
    /// Around the lines in their card, and between the card and what is above.
    pub const FILE_LIST_PAD: Pixels = px(6.);
    pub const FILE_BAR_BELOW: Pixels = px(12.);
    /// Around what a card says when it has no list.
    pub const FILE_EMPTY_PAD: Pixels = px(14.);
    /// Around the editor in its card; with what the editor itself leaves, its
    /// text stands 18 and 16 from the card's edges.
    pub const EDITOR_PAD_X: Pixels = px(6.);
    pub const EDITOR_PAD_Y: Pixels = px(8.);

    /// The settings pages: between the list at the left and the rest, and under
    /// the search above that list.
    pub const SETTINGS_SIDE_GAP: Pixels = px(16.);
    pub const SETTINGS_SEARCH_BELOW: Pixels = px(10.);
    /// A line of the game settings or of the start of a server: the least
    /// height, above and below, and between the name and its control. One with
    /// its field below the name has more room, and less between the two.
    pub const SETTINGS_ROW: Pixels = px(56.);
    pub const SETTINGS_ROW_PAD: Pixels = px(6.);
    pub const SETTINGS_ROW_GAP: Pixels = px(18.);
    pub const SETTINGS_WIDE_PAD: Pixels = px(10.);
    pub const SETTINGS_WIDE_GAP: Pixels = px(8.);
    /// A control at the right of its line, a list of long words, and a number.
    pub const SETTINGS_CONTROL: Pixels = px(176.);
    pub const SETTINGS_CHOICE_WIDE: Pixels = px(220.);
    pub const SETTINGS_NUMBER: Pixels = px(110.);
    /// A group's name above its first line and under it, lines of a long list
    /// that are laid out above and below the seen ones, and the line that says
    /// where its file is.
    pub const SETTINGS_GROUP_ABOVE: Pixels = px(12.);
    pub const SETTINGS_GROUP_BELOW: Pixels = px(2.);
    pub const SETTINGS_OVERDRAW: Pixels = px(300.);
    pub const SETTINGS_NOTE_ABOVE: Pixels = px(12.);
    /// A card of the app's settings: above and below what it holds, and under
    /// its title.
    pub const APP_CARD_PAD_Y: Pixels = px(16.);
    pub const APP_TITLE_BELOW: Pixels = px(10.);
    /// A card of settings one under another on that page: a line of it, the room
    /// above and below what a line holds, and above and below the lines.
    pub const APP_ROW: Pixels = px(56.);
    pub const APP_ROW_PAD: Pixels = px(6.);
    pub const APP_ROWS_PAD_Y: Pixels = px(4.);

    /// The curves of the last hour.
    pub const CURVE: Pixels = px(96.);
    pub const CURVE_LINE: Pixels = px(2.);
    /// How wide a part of a curve is that has one mean, where values are close.
    pub const CURVE_COLUMN: Pixels = px(5.);
    /// The value now, or the one under the mouse.
    pub const CURVE_DOT: Pixels = px(9.);
    /// A value with a gap on both sides, which no line can show.
    pub const CURVE_LONE_DOT: Pixels = px(4.);
    /// The vertical line under the mouse.
    pub const CURVE_POINTER: Pixels = px(1.);
    /// The row below the curve that says what happened when.
    pub const CURVE_MARKS: Pixels = px(32.);
    pub const CURVE_MARK_DOT: Pixels = px(7.);
    pub const CURVE_MARK_DOT_TOP: Pixels = px(3.);
    pub const CURVE_MARK_TEXT_TOP: Pixels = px(12.);
    /// Least space between two names in that row.
    pub const CURVE_MARK_GAP: Pixels = px(12.);

    /// Between cards.
    pub const CARD_GAP: Pixels = px(14.);

    /// The card of a curve: around it, and between its head and the curve.
    pub const CURVE_CARD_PAD_X: Pixels = px(18.);
    pub const CURVE_CARD_PAD_TOP: Pixels = px(14.);
    pub const CURVE_CARD_PAD_BOTTOM: Pixels = px(8.);
    pub const CURVE_HEAD_BELOW: Pixels = px(14.);
    /// Between a large value and what it is of.
    pub const READOUT_GAP: Pixels = px(8.);

    /// In a window lower than this the four cards of the performance page give
    /// up room, and the overview leaves its curve out while it has the notice
    /// of a crash.
    pub const SHORT_BELOW: Pixels = px(680.);
    /// The four cards of the performance page. In a window narrower than
    /// `PERF_NARROW_BELOW` two values side by side are smaller.
    pub const PERF_NARROW_BELOW: Pixels = px(1080.);
    pub const PERF_PAD_BOTTOM: Pixels = px(16.);
    pub const PERF_SHORT_PAD_Y: Pixels = px(10.);
    /// Around the large value of such a card, and above its sentence.
    pub const PERF_VALUE_ABOVE: Pixels = px(2.);
    pub const PERF_VALUE_BELOW: Pixels = px(8.);
    pub const PERF_LINE_ABOVE: Pixels = px(10.);
    pub const PERF_SHORT_LINE_ABOVE: Pixels = px(6.);
    /// Between the two values of a card with two curves, and between the dot,
    /// the name and the value of each.
    pub const LEGEND_GAP: Pixels = px(18.);
    pub const LEGEND_GAP_NARROW: Pixels = px(10.);
    pub const LEGEND_ITEM_GAP: Pixels = px(6.);

    /// Around the lines of the console, from the card's edges. Part of it is
    /// outside the lines' own box, where the focus mark goes.
    /// Between the time of a line of the console and what it says: two letters
    /// of the console.
    pub const CONSOLE_TIME_GAP: Pixels = px(13.);
    pub const CONSOLE_PAD_X: Pixels = px(18.);
    pub const CONSOLE_PAD_Y: Pixels = px(14.);
    pub const CONSOLE_FOCUS_ROOM: Pixels = px(4.);
    /// Kept free at the right, where the button for the logs folder lies.
    pub const CONSOLE_PAD_BUTTON: Pixels = px(42.);
    pub const CONSOLE_BUTTON_INSET: Pixels = px(8.);
    /// Around the command line: from the card's edges and inside its own box.
    pub const COMMAND_MARGIN: Pixels = px(10.);
    pub const COMMAND_PAD: Pixels = px(4.);
    pub const COMMAND_PAD_Y: Pixels = px(2.);
    /// The button that sends a command.
    pub const FIELD_BUTTON: Pixels = px(32.);
    /// Lines of the console that are laid out above and below the visible ones.
    pub const CONSOLE_OVERDRAW: Pixels = px(600.);
    /// How far a line and a page of the keyboard scroll the console.
    pub const CONSOLE_STEP: Pixels = px(44.);

    /// The list of players next to the console.
    pub const PLAYERS: Pixels = px(196.);
    pub const PLAYERS_PAD_X: Pixels = px(16.);
    pub const PLAYERS_PAD_Y: Pixels = px(14.);
    pub const PLAYERS_BAR_ABOVE: Pixels = px(10.);
    pub const PLAYERS_BAR_BELOW: Pixels = px(14.);
    pub const PLAYER_PAD_Y: Pixels = px(5.);
    pub const PLAYER_GAP: Pixels = px(10.);
    /// The square with the first letter of a player's name.
    pub const FACE: Pixels = px(24.);

    pub const POPUP_PAD: Pixels = px(16.);
    pub const POPUP_GAP: Pixels = px(8.);
    /// How far below its place a page, a dialog or a notice comes from.
    pub const ARRIVE: Pixels = px(8.);
    /// How much nearer to its button a menu or a list comes from.
    pub const OPENING: Pixels = px(4.);
    pub const DOWNLOADS: Pixels = px(330.);
    pub const MENU_PAD: Pixels = px(4.);
    pub const MENU_ITEM: Pixels = px(32.);
    pub const MENU_ITEM_PAD: Pixels = px(8.);
    pub const MENU_MAX: Pixels = px(296.);
    pub const DIALOG: Pixels = px(430.);
    pub const DIALOG_WIDE: Pixels = px(500.);
    pub const DIALOG_PAD: Pixels = px(24.);
    pub const DIALOG_GAP: Pixels = px(12.);
    /// The names at the left of a form in a dialog, and the two columns of
    /// what can be ticked in one.
    pub const DIALOG_LABEL: Pixels = px(84.);
    pub const DIALOG_COLUMNS: Pixels = px(18.);
    /// Where the list of downloads stands, from the window's edges.
    pub const DOWNLOADS_LEFT: Pixels = px(74.);
    pub const DOWNLOADS_BOTTOM: Pixels = px(18.);
    pub const DOWNLOADS_MAX: Pixels = px(380.);
    pub const DOWNLOADS_TITLE_BELOW: Pixels = px(6.);
    pub const DOWNLOAD_PAD: Pixels = px(10.);
    pub const DOWNLOAD_GAP: Pixels = px(10.);
    pub const DOWNLOAD_BAR_ABOVE: Pixels = px(7.);
    pub const TOAST_BOTTOM: Pixels = px(26.);
    pub const TOAST_PAD_Y: Pixels = px(8.);
    pub const TOAST_PAD_X: Pixels = px(16.);
    pub const TOAST_GAP: Pixels = px(14.);
    /// A notice of one line.
    pub const TOAST_LINE: Pixels = px(44.);
    /// What a page leaves free at its bottom while a notice of one line is up:
    /// it is 44 high and stands `TOAST_BOTTOM` above the window's edge, the page
    /// ends `PAGE_PAD_BOTTOM` above it, and 8 stay between them.
    pub const TOAST_ROOM: Pixels = px(26. + 44. + 8. - 24.);
    pub const TOOLTIP_PAD_X: Pixels = px(8.);
    pub const TOOLTIP_PAD_Y: Pixels = px(4.);

    /// A choice among many that wrap onto more lines.
    /// How far one press of an arrow scrolls.
    pub const SCROLL_STEP: Pixels = px(40.);
    pub const CHOICE_CHIP: Pixels = px(32.);
    pub const CHOICE_CHIP_PAD: Pixels = px(11.);
    pub const CHOICE_CHIP_GAP: Pixels = px(6.);

    /// A card of settings for something new.
    pub const FORM_PAD_X: Pixels = px(18.);
    pub const FORM_PAD_Y: Pixels = px(8.);
    pub const FORM_ROW: Pixels = px(60.);
    /// Above and below what a line holds, when it is taller than the line.
    pub const FORM_ROW_PAD: Pixels = px(8.);
    pub const FORM_ROW_GAP: Pixels = px(24.);
    pub const FORM_CONTROL: Pixels = px(270.);
    /// The line of a name that stands above its field, and above and below each
    /// line of the form to be added.
    pub const FORM_NAME: Pixels = px(24.);
    pub const FORM_LINE_PAD: Pixels = px(4.);
    /// A kind of server to choose in that form: how high its cell is, and the
    /// narrowest one before the kinds stand on two lines.
    pub const KIND_CELL: Pixels = px(56.);
    pub const KIND_CELL_MIN: Pixels = px(80.);
    /// The most that the lines of that form move apart where the card has room
    /// for more than them.
    pub const FORM_SPREAD: Pixels = px(48.);
    /// Between the parts of one control.
    pub const FORM_GAP: Pixels = px(8.);
    /// Between a card and what goes with it outside of it.
    pub const FORM_BAR_ABOVE: Pixels = px(16.);
    /// The number next to a slider.
    pub const SLIDER_VALUE: Pixels = px(54.);
    /// The most an installer's lines take before they scroll.
    pub const OUTPUT_LINES: Pixels = px(220.);

    /// The schedules page: rows, steps, and row menu.
    pub const SCHEDULE_ROW: Pixels = px(64.);
    pub const SCHEDULE_PAD_X: Pixels = px(14.);
    pub const SCHEDULE_ROW_GAP: Pixels = px(12.);
    pub const SCHEDULE_META_GAP: Pixels = px(16.);
    pub const SCHEDULE_RUN_GAP: Pixels = px(7.);
    pub const SCHEDULE_MORE_ABOVE: Pixels = px(10.);
    pub const SCHEDULE_ONLY_GAP: Pixels = px(10.);
    pub const SCHEDULE_MENU: Pixels = px(170.);
    pub const SCHEDULE_DAY_FIELD: Pixels = px(64.);
    pub const SCHEDULE_DAY_PAD: Pixels = px(9.);
    pub const STEP_GAP: Pixels = px(6.);
    pub const STEP_ROW: Pixels = px(52.);
    pub const STEP_PAD_X: Pixels = px(10.);
    pub const STEP_GRIP: Pixels = px(20.);
    pub const STEP_ICON: Pixels = px(32.);
    pub const STEP_VALUE_HEIGHT: Pixels = px(30.);
    pub const STEP_VALUE_PAD_X: Pixels = px(10.);

    /// The home page: search bar, folder headings, and server rows.
    pub const HOME_SEARCH_GAP: Pixels = px(10.);
    pub const HOME_SEARCH_BELOW: Pixels = px(14.);
    pub const HOME_GROUP_BELOW: Pixels = px(6.);
    pub const HOME_GROUP_PAD_X: Pixels = px(4.);
    pub const HOME_GROUP_ICON: Pixels = px(15.);
    pub const HOME_LIST_PAD: Pixels = px(6.);
    pub const HOME_ROW: Pixels = px(54.);
    pub const HOME_ROW_PAD_X: Pixels = px(10.);
    pub const HOME_ROW_GAP: Pixels = px(14.);
    pub const HOME_TILE: Pixels = px(36.);
    // The page of contents.
    pub const CONTENT_ROW: Pixels = px(56.);
    pub const CONTENT_ROW_PAD_X: Pixels = px(10.);
    pub const CONTENT_ROW_GAP: Pixels = px(14.);
    /// Right of the menu of a line.
    pub const CONTENT_MENU_PAD: Pixels = px(6.);
    pub const CONTENT_TILE: Pixels = px(36.);
    /// The column of the button of a line.
    pub const CONTENT_ACT: Pixels = px(100.);
    /// A card with a few words and one button.
    pub const CONTENT_CARD_PAD: Pixels = px(10.);
    pub const CONTENT_CARD_PAD_LEFT: Pixels = px(18.);
    pub const CONTENT_GAP: Pixels = px(12.);
    pub const CONTENT_TABS_BELOW: Pixels = px(14.);
    /// Between a button and the menu it opens.
    pub const CONTENT_MENU_GAP: Pixels = px(4.);
    /// The columns of a line of a world: its size, and whether it is used.
    pub const WORLD_SIZE: Pixels = px(100.);
    pub const WORLD_USE: Pixels = px(150.);
    // The window for the user's own files: where to let go of them, and the
    // name of the address field.
    pub const PUT_PAD_Y: Pixels = px(26.);
    pub const PUT_PAD_X: Pixels = px(16.);
    pub const PUT_GAP: Pixels = px(12.);
    pub const PUT_LABEL_ABOVE: Pixels = px(18.);
    pub const PUT_LABEL_BELOW: Pixels = px(8.);

    /// The page of the launcher: the card of the link, the card of what is in
    /// the way, and the letter of a file.
    pub const FRIENDS_INVITE: Pixels = px(56.);
    pub const FRIENDS_WARN: Pixels = px(52.);
    pub const FRIENDS_FACE: Pixels = px(36.);

    /// The words over a group of lines in a list.
    pub const GROUP_HEAD: Pixels = px(26.);

    /// A line of the page of players, its face and what stands in it.
    pub const USER_ROW: Pixels = px(52.);
    pub const USER_ROW_PAD_X: Pixels = px(10.);
    pub const USER_ROW_GAP: Pixels = px(14.);
    pub const USER_FACE: Pixels = px(32.);
    /// As many lines of those who came and are not on the whitelist are seen
    /// before their card scrolls.
    pub const ASKED_ROWS: f32 = 3.5;
    pub const USER_BADGE_GAP: Pixels = px(6.);
    pub const USER_BADGE_PAD_X: Pixels = px(8.);
    pub const USER_BADGE_PAD_Y: Pixels = px(2.);
    /// The field that looks for a player.
    pub const USERS_SEARCH: Pixels = px(190.);

    /// The page of the connection. The card of the address: around it, above and
    /// below the line with the address, and the least height of the line that
    /// says how it is.
    pub const REACH_PAD: Pixels = px(18.);
    pub const REACH_LINE_ABOVE: Pixels = px(8.);
    pub const REACH_LINE_BELOW: Pixels = px(12.);
    pub const REACH_SAID: Pixels = px(20.);
    /// The lines of what may be in the way: their room, their height, their two
    /// first columns and what stands around them.
    pub const WHY_ABOVE: Pixels = px(12.);
    pub const WHY_GAP: Pixels = px(4.);
    pub const WHY_ROW: Pixels = px(44.);
    pub const WHY_ICON: Pixels = px(20.);
    pub const WHY_NAME: Pixels = px(118.);
    pub const WHY_COLUMNS: Pixels = px(10.);
    pub const WHY_PAD_LEFT: Pixels = px(12.);
    pub const WHY_PAD_RIGHT: Pixels = px(8.);
    /// The card of the ports: around it, beside its head, a line, and the
    /// columns of a number, a protocol and what is known of it.
    pub const PORTS_PAD: Pixels = px(6.);
    pub const PORTS_PAD_TOP: Pixels = px(12.);
    pub const PORTS_HEAD_PAD: Pixels = px(12.);
    pub const PORT_ROW: Pixels = px(44.);
    pub const PORT_NUMBER: Pixels = px(80.);
    pub const PORT_PROTO: Pixels = px(50.);
    pub const PORT_STATE: Pixels = px(150.);
    pub const PORT_COLUMNS: Pixels = px(14.);
    /// The card of the address at home, and between its name and it.
    pub const REACH_FOOT_PAD: Pixels = px(12.);
    pub const REACH_FOOT_PAD_LEFT: Pixels = px(18.);
    pub const REACH_FOOT_NAME_GAP: Pixels = px(10.);
    /// The steps of the guide: the square with its number, between it and its
    /// words, between two steps, and the cells of its table.
    pub const GUIDE_NUMBER_BOX: Pixels = px(22.);
    pub const GUIDE_STEP_GAP: Pixels = px(10.);
    pub const GUIDE_STEPS_GAP: Pixels = px(12.);
    pub const GUIDE_CELL_PAD: Pixels = px(3.);
    pub const GUIDE_CELL_GAP: Pixels = px(12.);
    pub const GUIDE_PROTO: Pixels = px(28.);
    pub const GUIDE_NUMBER: Pixels = px(84.);
    pub const GUIDE_ADDRESS: Pixels = px(92.);
    /// The least of the table's lines that stays seen where it has to scroll.
    pub const GUIDE_TABLE: Pixels = px(72.);
    /// The height of the guide beside the lines of its table, with the window's
    /// room around it, and what the words about a second router add.
    pub const GUIDE_REST: Pixels = px(378.);
    pub const GUIDE_BEHIND: Pixels = px(69.);
    /// A button in a line of a list.
    pub const CONTROL_COMPACT: Pixels = px(32.);

    /// The card with the way to CurseForge.
    pub const WEB_PAD_X: Pixels = px(20.);
    pub const WEB_PAD_Y: Pixels = px(18.);
    /// The same card where modpacks are found.
    pub const PACK_WEB_PAD_X: Pixels = px(24.);
    pub const PACK_WEB_PAD_Y: Pixels = px(22.);
    /// Finding: the card of what narrows a search, the order beside the box, a
    /// card of a result with its picture, and the room between two of them.
    pub const FOUND_FILTERS: Pixels = px(216.);
    pub const FOUND_SORT: Pixels = px(124.);
    pub const FOUND_GAP: Pixels = px(14.);
    pub const FOUND_PAD: Pixels = px(14.);
    pub const FOUND_PICTURE: Pixels = px(56.);
    /// The padding, the name, two lines of what it does and its categories.
    pub const FOUND_CARD: Pixels = px(112.);
    pub const FOUND_DESCRIPTION_BELOW: Pixels = px(8.);
    pub const FOUND_BETWEEN: Pixels = px(10.);
    /// What a scroll bar takes at the right of what it scrolls: its thumb, 4
    /// from the edge and 8 wide when pointed at, and 4 clear of what is beside
    /// it.
    pub const BAR_ROOM: Pixels = px(16.);
    pub const FOUND_HEADING_ABOVE: Pixels = px(16.);
    pub const FOUND_TAG_GAP: Pixels = px(6.);
    pub const FOUND_TAG_PAD: Pixels = px(9.);
    pub const FOUND_TAG_PAD_NO: Pixels = px(5.);
    pub const FOUND_TAG_ICON: Pixels = px(14.);
    /// A line of the window of versions, the room between two, and how high the
    /// five that are seen at once are.
    pub const VERSION_ROW: Pixels = px(40.);
    pub const VERSION_GAP: Pixels = px(4.);
    pub const VERSIONS_SEEN: Pixels = px(216.);
    /// The picture of the chosen modpack.
    pub const PACK_TILE: Pixels = px(48.);
    /// The card of a server's pack, how high the list of what is in it can be,
    /// and the name of a place in the window of what was replaced.
    pub const PACK_PAD_Y: Pixels = px(8.);
    pub const PACK_PAD_X: Pixels = px(6.);
    pub const PACK_INSIDE: Pixels = px(236.);
    pub const PACK_KEPT_ROW: Pixels = px(44.);
    /// As much of the list of kept files as is shown without scrolling.
    pub const PACK_KEPT_LIST: Pixels = px(264.);
    pub const HOME_STATE: Pixels = px(156.);
    pub const HOME_PLAYERS: Pixels = px(74.);
    pub const HOME_MEMORY: Pixels = px(84.);
    pub const HOME_ACTION: Pixels = px(92.);
    pub const HOME_META_GAP: Pixels = px(7.);
    pub const HOME_META_ICON: Pixels = px(14.);
    pub const FOUND_NONE_PAD_Y: Pixels = px(26.);

    // The menu of the right button, and the field of a name beside a tile
    pub const CONTEXT_MENU: Pixels = px(188.);
    pub const CONTEXT_PAD: Pixels = px(6.);
    pub const CONTEXT_ITEM_PAD: Pixels = px(10.);
    pub const CONTEXT_ITEM_GAP: Pixels = px(10.);
    /// Between two groups of entries.
    pub const CONTEXT_SPLIT: Pixels = px(6.);
    /// How near the edge of the window it may come.
    pub const CONTEXT_MARGIN: Pixels = px(8.);
    /// Between a tile of the rail and the field beside it.
    pub const BESIDE_GAP: Pixels = px(10.);

    /// The backups page: summary card, usage bar, and backup rows.
    pub const BACKUP_SUM_PAD_X: Pixels = px(18.);
    pub const BACKUP_SUM_PAD_Y: Pixels = px(16.);
    pub const BACKUP_SUM_GAP: Pixels = px(32.);
    pub const BACKUP_USE_MAX: Pixels = px(220.);
    pub const BACKUP_BAR_ABOVE: Pixels = px(9.);
    pub const BACKUP_LIST_PAD: Pixels = px(8.);
    pub const BACKUP_ROW: Pixels = px(56.);
    pub const BACKUP_ROW_PAD_X: Pixels = px(10.);
    pub const BACKUP_ROW_GAP: Pixels = px(14.);
    pub const BACKUP_SIZE_COL: Pixels = px(76.);
    /// Above and below the rows of the settings of the backups.
    pub const BACKUP_SETTINGS_PAD: Pixels = px(4.);
    /// How high the list of what a limit deletes is at most, in its question.
    pub const BACKUP_DOOMED_LIST: Pixels = px(236.);

    /// The keyboard focus mark, and its distance from the control.
    pub const FOCUS_LINE: Pixels = px(2.);
    pub const FOCUS_GAP: Pixels = px(2.);
}

/// Below a curve, in `color::BAR`.
pub const CURVE_FILL_OPACITY: f32 = 0.18;
/// Below a curve where it is too high, in `color::WAIT`.
pub const CURVE_FILL_HIGH_OPACITY: f32 = 0.42;

/// A second line in a popup, in `color::TEXT`.
pub const POPUP_CAPTION_OPACITY: f32 = 0.75;

/// A disabled control.
pub const DISABLED_OPACITY: f32 = 0.45;
/// The name and picture of what is turned off.
pub const OFF_OPACITY: f32 = 0.5;

/// A tile of the rail while it is dragged, and the copy that follows the mouse.
pub const DRAGGED_OPACITY: f32 = 0.35;
pub const GHOST_OPACITY: f32 = 0.95;

pub mod motion {
    use std::time::Duration;

    /// A colour, a switch, the ground under what is pressed.
    pub const QUICK: Duration = Duration::from_millis(120);
    /// What goes.
    pub const LEAVE: Duration = Duration::from_millis(120);
    /// What changes its place, its height or its width.
    pub const MOVE: Duration = Duration::from_millis(200);
    /// What comes.
    pub const ENTER: Duration = Duration::from_millis(200);
    /// The two points of the curve that all of them slow down by.
    pub const SLOWING: (f32, f32, f32, f32) = (0.2, 0., 0., 1.);
    /// One turn of the download ring while the size is unknown.
    pub const RING_TURN: Duration = Duration::from_millis(1200);
    /// How long a curve takes to new values.
    pub const CURVE: Duration = Duration::from_millis(600);
    /// The least time between two frames of a moving curve. It draws at the
    /// first refresh of the screen after that: 60 to 80 times a second.
    pub const CURVE_FRAME: Duration = Duration::from_millis(10);
    /// How long the pointer rests on a control before its tooltip comes.
    pub const TIP: Duration = Duration::from_millis(500);
    /// How long a notice stays.
    pub const TOAST: Duration = Duration::from_secs(6);
    /// How long after a dialog came its button that agrees to something does
    /// not answer yet.
    pub const ARM: Duration = Duration::from_millis(500);
}

pub const FONT: &str = "Pretendard";
pub const FONT_MONO: &str = "D2Coding";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub family: &'static str,
    pub size: Pixels,
    pub line: Pixels,
    pub weight: FontWeight,
}

pub mod text {
    use super::{FONT, FONT_MONO, FontWeight, TextStyle, px};

    const fn style(size: f32, line: f32, weight: f32) -> TextStyle {
        TextStyle {
            family: FONT,
            size: px(size),
            line: px(line),
            weight: FontWeight(weight),
        }
    }

    pub const TITLE: TextStyle = style(24., 31., 700.);
    pub const NUMBER: TextStyle = style(20., 30., 600.);
    /// The server name above the menu.
    pub const SERVER_NAME: TextStyle = style(16., 21., 600.);
    /// The letter on a server of the rail.
    pub const SERVER_LETTER: TextStyle = style(17., 21., 700.);
    /// The letter of a server on the tile of a closed folder.
    pub const FOLDER_LETTER: TextStyle = style(8., 15., 700.);
    /// Card titles and the primary button.
    pub const HEADING: TextStyle = style(14., 21., 600.);
    /// Menu items, other buttons, names of settings.
    pub const LABEL: TextStyle = style(14., 21., 500.);
    pub const BODY: TextStyle = style(14., 21., 400.);
    pub const CAPTION: TextStyle = style(12., 18., 400.);
    pub const BADGE: TextStyle = style(12., 18., 600.);
    /// Console, addresses and JVM options.
    pub const CONSOLE: TextStyle = TextStyle {
        family: FONT_MONO,
        ..style(13., 22., 400.)
    };
}

pub trait StyledText: Styled {
    fn text(self, style: TextStyle) -> Self {
        self.font_family(style.family)
            .text_size(style.size)
            .line_height(style.line)
            .font_weight(style.weight)
    }

    /// Digits of equal width, so that a changing number does not shake.
    fn tabular(self) -> Self {
        self.font_features(FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)])))
    }
}

impl<T: Styled> StyledText for T {}
