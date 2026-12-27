//! The window of the server manager: what connects the core, which knows no
//! screen, to the screens of `mcsm-ui`.

pub mod app;
pub mod backend;
pub mod demo;
mod downloads;
mod eula;
pub mod logfile;
pub mod messages;
pub mod pages;
pub mod session;
mod shell;
pub mod single;
pub mod tray;
pub mod win;

pub use app::{
    AppModel, CloseAction, Content, Desktop, Notification, Page, Question, ServerItem, ServerView,
    Stuck, on_close, open_main_window,
};
pub use backend::{Backend, CoreBackend, FilesApi, Fut, ParentFolder, ServerEntry};
pub use messages::{
    Notice, explain, explain_broken, explain_problem, explain_start, explain_warning,
};
