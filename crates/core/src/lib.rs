//! Everything the server manager does that has no screen.

/// Name of the app's folder under `%LOCALAPPDATA%`.
pub const APP_ID: &str = "mc-server-manager";
/// Name shown to the user, as the owner of the app chose it.
pub const APP_NAME: &str = "oli server manager";

use std::sync::Arc;

pub mod backup;
pub mod catalog;
pub mod config;
pub mod content;
pub mod copy;
pub mod core_change;
pub mod cores;
pub mod elevated;
pub mod error;
pub mod exchange;
pub mod files;
pub mod friends;
pub mod handover;
pub mod http;
pub mod import;
pub mod install;
pub mod installed;
pub mod java;
pub mod job;
pub mod jobs;
pub mod layout;
pub mod level;
pub mod logfile;
pub mod metrics;
pub mod model;
pub mod net_agent;
mod output;
pub mod packs;
pub mod paths;
pub mod people;
pub mod ping;
pub mod places;
pub mod plans;
pub mod provider;
pub mod reach;
pub mod rights;
pub mod run;
pub mod schedule;
pub mod single;
pub mod store;
mod together;
pub mod update;
pub mod web_files;

pub use error::{Error, Instead, Result};

/// What the parts of the core that do something for the user work with.
#[derive(Clone)]
pub struct CoreCtx {
    pub paths: paths::Paths,
    pub http: Arc<http::Http>,
    pub store: Arc<store::Store>,
    pub java: Arc<java::JavaStore>,
    pub catalog: Arc<catalog::Catalog>,
    pub jobs: Arc<jobs::Jobs>,
    pub layout: Arc<layout::LayoutStore>,
    pub plans: Arc<plans::PlanStore>,
    pub cores: Arc<cores::Cores>,
    pub contents: Arc<content::Contents>,
    pub reach: Arc<reach::Reach>,
}
