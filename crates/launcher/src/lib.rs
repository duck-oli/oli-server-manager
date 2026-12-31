//! The launcher for the friends of who runs a server.

pub mod account;
pub mod app;
pub mod backend;
pub mod choices;
mod count;
pub mod demo;
pub mod desk;
mod downloads;
pub mod error;
pub mod fit;
pub mod game;
pub mod hands;
pub mod line;
pub mod loaders;
pub mod logs;
mod net;
pub mod one;
mod order;
pub mod own;
mod pages;
mod parts;
pub mod paths;
pub mod place;
pub mod play;
mod rail;
mod server_menu;
pub mod servers;
pub mod setup;
mod shell;
pub mod shown;
pub mod start;
pub mod tray;
pub mod updates;
pub mod win;
pub mod work;

pub use error::{Error, Result};
