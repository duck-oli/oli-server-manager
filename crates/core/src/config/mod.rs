//! The settings files of a server.

pub mod properties;
pub mod schema;

pub use properties::{Properties, load, save_changes};
