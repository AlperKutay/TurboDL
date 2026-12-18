//! The Telegram bot (TS `apps/desktop/src/main/telegram`): one private chat controls TurboDL over Telegram's long
//! polling. This part is the Bot API client, the bot's loop, what the bound chat can ask of it and how it follows
//! the jobs it starts, the outbox every message and edit goes through, and the bot's pure model: the wire types the
//! app shows, the Bot API objects it reads, what a message means, who may talk to it, the prompts, every text, and
//! the state file it keeps between runs.

pub mod bot;
pub mod bot_api;
mod bot_jobs;
pub mod bot_owner;
pub mod gate;
pub mod intent;
pub mod outbox;
pub mod prompts;
pub mod state;
pub mod texts;
pub mod types;
