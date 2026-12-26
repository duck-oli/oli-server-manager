//! Everything the server manager does that has no screen.

/// Name of the app's folder under `%LOCALAPPDATA%`.
pub const APP_ID: &str = "mc-server-manager";
/// Name shown to the user.
pub const APP_NAME: &str = "서버 구동기";

pub mod catalog;
pub mod config;
pub mod error;
pub mod files;
pub mod http;
pub mod java;
pub mod model;
pub mod paths;
pub mod provider;
pub mod store;

pub use error::{Error, Result};
