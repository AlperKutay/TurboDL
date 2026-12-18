//! Settings' Telegram section without a window (`TelegramSection.tsx`): the status line, what each button asks of
//! the app, and what an answer does to the section. The whole window with the fake Telegram is
//! `tests/window_flows.rs`.

use turbodl_app::ui::telegram_section::{
    COULD_NOT_CHANGE, PREVIEW_NOTE, TelegramAnswer, TelegramCall, TelegramForm, bound_line,
    pairing_line, preview_note, saved_line, status_line,
};
use turbodl_core::telegram::types::{TelegramPairing, TelegramState, TelegramStatus};

const TOKEN: &str = "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const CHAT_ID_PROBLEM: &str = "A chat id is a whole number above 0.";

fn status(state: TelegramState) -> TelegramStatus {
    TelegramStatus {
        state,
        token_set: false,
        bot: None,
        chat_id: None,
        enabled: false,
        pairing: None,
        paired_at: None,
        error: None,
    }
}

#[test]
fn says_the_bots_state_in_the_tsx_words() {
    for (state, text) in [
        (TelegramState::Off, "Off."),
        (TelegramState::NoToken, "No bot token yet."),
        (TelegramState::Connecting, "Connecting…"),
        (TelegramState::TokenRejected, "Telegram rejected the token."),
        (
            TelegramState::TokenUnreadable,
            "TurboDL couldn't read the saved token. Save it again.",
        ),
        (
            TelegramState::Conflict,
            "Another program is using this bot's token.",
        ),
        (
            TelegramState::Offline,
            "Can't reach Telegram; trying again.",
        ),
    ] {
        assert_eq!(status_line(&status(state)), text);
    }
    assert_eq!(
        status_line(&status(TelegramState::Ok)),
        "Connected as @bot."
    );
    let named = TelegramStatus {
        bot: Some("turbo_bot".into()),
        ..status(TelegramState::Ok)
    };
    assert_eq!(status_line(&named), "Connected as @turbo_bot.");
}

#[test]
fn names_the_saved_token_the_bound_chat_and_a_live_pairing() {
    assert_eq!(saved_line(&status(TelegramState::Off)), "Saved");
    let named = TelegramStatus {
        bot: Some("turbo_bot".into()),
        ..status(TelegramState::Ok)
    };
    assert_eq!(saved_line(&named), "Saved (@turbo_bot)");
    assert_eq!(bound_line(42), "Bound to 42");

    let pairing = TelegramStatus {
        pairing: Some(TelegramPairing {
            code: "123456".into(),
            expires_at: 10_000,
        }),
        ..status(TelegramState::Connecting)
    };
    // the TSX's words, "@" and all, before the bot knows its name
    assert_eq!(
        pairing_line(&pairing, 9_999).as_deref(),
        Some("Send /start 123456 to @your bot in Telegram.")
    );
    let named = TelegramStatus {
        bot: Some("turbo_bot".into()),
        ..pairing.clone()
    };
    assert_eq!(
        pairing_line(&named, 0).as_deref(),
        Some("Send /start 123456 to @turbo_bot in Telegram.")
    );
    // ran out, or a chat is bound already
    assert_eq!(pairing_line(&pairing, 10_000), None);
    let bound = TelegramStatus {
        chat_id: Some(42),
        ..pairing
    };
    assert_eq!(pairing_line(&bound, 0), None);
}

#[test]
fn has_the_preview_note_until_the_switch() {
    assert!(PREVIEW_NOTE.contains("separate test bot"), "{PREVIEW_NOTE}");
    assert_eq!(
        preview_note(),
        (!turbodl_app::cli_install::INSTALL_CLI_COMMAND).then_some(PREVIEW_NOTE)
    );
}

#[test]
fn saving_the_token_trims_it_empties_the_field_first_and_ends_replacing_once_it_worked() {
    let mut form = TelegramForm::new();
    form.token = "   ".into();
    assert_eq!(form.save_token(), None, "nothing typed");
    form.replace();
    form.token = format!("  {TOKEN}\n");
    assert_eq!(
        form.save_token(),
        Some(TelegramCall::Token(Some(TOKEN.to_string())))
    );
    // the field is emptied as the call goes, whatever it answers
    assert_eq!(form.token, "");
    assert!(form.is_busy());
    assert!(form.is_replacing());
    form.answered(TelegramAnswer::Done);
    assert!(!form.is_busy());
    assert!(!form.is_replacing());
}

#[test]
fn a_refused_token_shows_the_apps_message_and_keeps_replacing() {
    let mut form = TelegramForm::new();
    form.replace();
    form.token = "nope".into();
    assert_eq!(
        form.save_token(),
        Some(TelegramCall::Token(Some("nope".into())))
    );
    form.answered(TelegramAnswer::Refused(
        "That doesn't look like a bot token from @BotFather.".into(),
    ));
    assert_eq!(
        form.error(),
        "That doesn't look like a bot token from @BotFather."
    );
    assert!(form.is_replacing());
    assert_eq!(form.token, "");
    // a call that failed says so in the section's own words; the next that works clears it
    assert!(form.set_enabled(true).is_some());
    form.answered(TelegramAnswer::Failed);
    assert_eq!(form.error(), COULD_NOT_CHANGE);
    assert_eq!(COULD_NOT_CHANGE, "Couldn't change the Telegram bot.");
    assert!(form.remove_token().is_some());
    form.answered(TelegramAnswer::Done);
    assert_eq!(form.error(), "");
}

#[test]
fn replace_shows_the_token_field_and_cancel_hides_it_again() {
    let saved = TelegramStatus {
        token_set: true,
        ..status(TelegramState::Ok)
    };
    let mut form = TelegramForm::new();
    assert!(form.shows_token_field(&status(TelegramState::NoToken)));
    assert!(!form.shows_token_field(&saved));
    form.replace();
    assert!(form.shows_token_field(&saved));
    form.token = "half typed".into();
    form.cancel_replace();
    assert!(!form.shows_token_field(&saved));
    assert_eq!(form.token, "");
}

#[test]
fn bind_takes_a_whole_number_above_0_and_empties_the_field_once_it_worked() {
    let mut form = TelegramForm::new();
    for bad in ["abc", "1.5", "0", "-3", "1e400", "9007199254740992"] {
        form.chat = bad.into();
        assert_eq!(form.bind(), None, "{bad}");
        assert_eq!(form.error(), CHAT_ID_PROBLEM, "{bad}");
        assert!(!form.is_busy());
    }
    form.chat = String::new();
    assert_eq!(form.bind(), None, "nothing typed");
    form.chat = " 42 ".into();
    assert_eq!(form.bind(), Some(TelegramCall::Chat(Some(42))));
    form.answered(TelegramAnswer::Done);
    assert_eq!(form.chat, "");
    assert_eq!(form.error(), "");
    // a refused bind keeps what was typed
    form.chat = "77".into();
    assert_eq!(form.bind(), Some(TelegramCall::Chat(Some(77))));
    form.answered(TelegramAnswer::Refused("No.".into()));
    assert_eq!(form.chat, "77");
}

#[test]
fn one_call_at_a_time() {
    let mut form = TelegramForm::new();
    assert_eq!(form.pair(), Some(TelegramCall::Pair));
    assert_eq!(form.unpair(), None);
    assert_eq!(form.set_enabled(false), None);
    form.answered(TelegramAnswer::Done);
    assert_eq!(form.unpair(), Some(TelegramCall::Chat(None)));
    form.answered(TelegramAnswer::Done);
    assert_eq!(form.set_enabled(false), Some(TelegramCall::Enabled(false)));
}

#[test]
fn never_shows_the_token_in_its_debug_text() {
    let mut form = TelegramForm::new();
    form.token = TOKEN.into();
    assert!(!format!("{form:?}").contains(TOKEN));
    let call = form.save_token().unwrap();
    assert!(!format!("{call:?}").contains(TOKEN));
}
