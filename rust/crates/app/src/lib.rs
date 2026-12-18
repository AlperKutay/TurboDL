//! `turbodl-app` as a library: `AppCore` and what it is built from. `main.rs` runs it.

pub mod autostart;
pub mod cli_install;
pub mod clipboard;
mod controller;
pub mod core;
pub mod crash;
pub mod instagram;
pub mod instagram_browser;
pub mod instance;
pub mod lifecycle;
pub mod migrate;
pub mod native_host;
pub mod notify;
mod paths;
pub mod pending;
pub mod power;
pub mod session_crypt;
pub mod settings_io;
mod tasks;
pub mod ui;
