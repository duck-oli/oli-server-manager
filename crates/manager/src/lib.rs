//! The window of the server manager: what connects the core, which knows no
//! screen, to the screens of `mcsm-ui`.

mod address;
pub mod app;
pub mod autostart;
pub mod awake;
pub mod backend;
mod command_line;
pub mod demo;
mod downloads;
mod each;
mod eula;
mod installed;
pub mod installer;
mod itself;
mod lan;
mod link;
pub mod messages;
pub mod notices;
mod open;
pub mod pages;
mod put_off;
mod rail;
mod server_menu;
pub mod session;
mod shell;
mod stops;
pub mod tray;
pub mod update;
pub mod win;

pub use app::{
    AppModel, BackupDemo, CloseAction, Content, ContentDemo, CoreDemo, CoreOp, Desktop,
    FriendsDemo, HomeDemo, Instead, Notification, PackChange, PackDemo, Page, Part, PeopleDemo,
    Question, ReachDemo, ScheduleDemo, ServerItem, ServerView, Stuck, Update, on_close,
    open_main_window, open_main_window_then,
};
pub use backend::{
    Backend, BrokenWhy, Changed, Connection, ConnectionChange, CoreBackend, CoreSeen, FilesApi,
    Fut, KeptIn, NoAddress, ParentFolder, Removed, ScheduleChange, ServerChanges, ServerEntry,
    Template, WayBack,
};
pub use lan::lan_address;
pub use link::chosen::{Choices, Put, Sent};
// Shared with the launcher.
pub use mcsm_core::{logfile, single};
pub use messages::{
    Notice, explain, explain_broken, explain_copy, explain_problem, explain_start, explain_warning,
};
pub use open::{OpenError, Place};
