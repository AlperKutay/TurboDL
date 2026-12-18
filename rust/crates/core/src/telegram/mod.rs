//! The Telegram bot (TS `apps/desktop/src/main/telegram`): one private chat controls TurboDL over Telegram's long
//! polling. This part is the Bot API client, the bot's loop, what the bound chat can ask of it and how it follows
//! the jobs it starts, the outbox every message and edit goes through, the service that runs one bot at a time on the
//! saved token (and pairs a chat), the token's files, and the bot's pure model: the wire types the app shows, the Bot
//! API objects it reads, what a message means, who may talk to it, the prompts, every text, and the state file it
//! keeps between runs.

pub mod bot;
pub mod bot_api;
mod bot_jobs;
mod bot_list;
pub mod bot_owner;
mod bot_recovery;
pub mod gate;
pub mod intent;
pub mod outbox;
pub mod prompts;
pub mod service;
pub mod state;
pub mod texts;
pub mod token_store;
pub mod types;

/// A caught panic's words: its message, when it has one.
pub(crate) fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown error".to_string())
}

#[cfg(test)]
mod tests {
    use super::panic_message;

    #[test]
    fn a_panic_is_told_by_its_message_or_as_unknown() {
        let words = |f: fn()| panic_message(&*std::panic::catch_unwind(f).unwrap_err());
        let told = [
            words(|| panic!("plain")),
            words(|| panic!("{}", "formatted")),
            words(|| std::panic::panic_any(42)),
        ];
        assert_eq!(told, ["plain", "formatted", "unknown error"]);
    }
}
