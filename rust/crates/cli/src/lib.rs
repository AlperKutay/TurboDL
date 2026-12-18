//! The `turbodl` command (TS `apps/desktop/src/cli`): downloads, Instagram jobs and the Telegram bot through a running
//! TurboDL's local jobs API, found and started through `api.json`.

pub mod args;
pub mod client;
pub mod discover;
pub mod exit;
pub mod output;
pub mod process;
pub mod run;
pub mod seams;
pub mod secret;
pub mod wire;
