//! What the bot reads from an update: the gate and `/start <code>` (TS `test/telegram/gate.test.ts`) and what a
//! message means (TS `test/telegram/intent.test.ts`), plus the Bot API objects read tolerantly.

use serde_json::json;
use turbodl_core::telegram::gate::{OwnerUpdate, PairingStart, owner_update, pairing_start};
use turbodl_core::telegram::intent::{Command, Intent, read_intent};
use turbodl_core::telegram::types::{
    TgCallbackQuery, TgChat, TgDocument, TgMessage, TgUser, Update,
};

fn msg_in(chat_id: i64, text: &str, chat_type: &str) -> TgMessage {
    TgMessage {
        message_id: 1,
        date: Some(0),
        chat: TgChat {
            id: chat_id,
            chat_type: Some(chat_type.into()),
        },
        from: Some(TgUser {
            id: chat_id,
            username: None,
        }),
        text: Some(text.into()),
        document: None,
    }
}

fn msg(chat_id: i64, text: &str) -> TgMessage {
    msg_in(chat_id, text, "private")
}

fn update() -> Update {
    Update {
        update_id: 1,
        message: None,
        callback_query: None,
        edited_message: None,
        channel_post: None,
    }
}

fn with_message(m: TgMessage) -> Update {
    Update {
        message: Some(m),
        ..update()
    }
}

fn press(from: i64, message: Option<TgMessage>, data: Option<&str>) -> Update {
    Update {
        callback_query: Some(TgCallbackQuery {
            id: "c".into(),
            from: TgUser {
                id: from,
                username: None,
            },
            message,
            data: data.map(String::from),
        }),
        ..update()
    }
}

// gate drops everything not from the bound private chat

#[test]
fn answers_a_text_message_from_the_bound_private_chat() {
    let m = msg(42, "nasa");
    assert_eq!(
        owner_update(&with_message(m.clone()), Some(42)),
        Some(OwnerUpdate::Message(m))
    );
}

#[test]
fn answers_a_press_from_the_bound_chats_owner() {
    let mut u = press(42, Some(msg(42, "x")), Some("go"));
    u.callback_query.as_mut().unwrap().id = "c1".into();
    assert_eq!(
        owner_update(&u, Some(42)),
        Some(OwnerUpdate::Press {
            id: "c1".into(),
            chat_id: 42,
            message_id: 1,
            data: "go".into(),
        })
    );
}

#[test]
fn drops_the_rest() {
    assert_eq!(owner_update(&with_message(msg(43, "hi")), Some(42)), None);
    assert_eq!(
        owner_update(&with_message(msg_in(42, "hi", "group")), Some(42)),
        None
    );
    let edited = Update {
        edited_message: Some(serde_json::to_value(msg(42, "hi")).unwrap()),
        ..update()
    };
    assert_eq!(owner_update(&edited, Some(42)), None);
    let post = Update {
        channel_post: Some(serde_json::to_value(msg(42, "hi")).unwrap()),
        ..update()
    };
    assert_eq!(owner_update(&post, Some(42)), None);
    assert_eq!(
        owner_update(&press(99, Some(msg(42, "x")), Some("go")), Some(42)),
        None
    );
    assert_eq!(
        owner_update(
            &press(42, Some(msg_in(42, "x", "group")), Some("go")),
            Some(42)
        ),
        None
    );
    assert_eq!(owner_update(&press(42, None, Some("go")), Some(42)), None);
    assert_eq!(
        owner_update(&press(42, Some(msg(42, "x")), None), Some(42)),
        None
    );
    assert_eq!(owner_update(&with_message(msg(42, "hi")), None), None);
}

#[test]
fn drops_a_chat_without_a_type_and_negative_ids() {
    let mut untyped = msg(42, "hi");
    untyped.chat.chat_type = None;
    assert_eq!(owner_update(&with_message(untyped), Some(42)), None);
    // a group's id is negative: never the bound chat
    assert_eq!(
        owner_update(&with_message(msg_in(-42, "hi", "group")), Some(42)),
        None
    );
    // a message that fails the gate is not read as a press, even with one beside it
    let both = Update {
        message: Some(msg(43, "hi")),
        ..press(42, Some(msg(42, "x")), Some("go"))
    };
    assert_eq!(owner_update(&both, Some(42)), None);
}

// pairingStart reads the code

#[test]
fn reads_start_with_a_six_digit_code_from_a_private_chat() {
    let code = |chat_id: i64, code: &str| {
        Some(PairingStart {
            chat_id,
            code: code.into(),
        })
    };
    assert_eq!(
        pairing_start(&with_message(msg(7, "/start 123456"))),
        code(7, "123456")
    );
    assert_eq!(
        pairing_start(&with_message(msg(7, "/start@turbo_bot 123456"))),
        code(7, "123456")
    );
    assert_eq!(
        pairing_start(&with_message(msg(7, "  /START 123456 \n"))),
        code(7, "123456")
    );
}

#[test]
fn ignores_groups_a_missing_code_and_a_short_code() {
    assert_eq!(
        pairing_start(&with_message(msg_in(7, "/start 123456", "group"))),
        None
    );
    for text in [
        "/start",
        "/start 12345",
        "hello 123456",
        "/start 1234567",
        "",
        // JS `\d` and `\w` are ASCII
        "/start ١٢٣٤٥٦",
        "/start@bötname 123456",
    ] {
        assert_eq!(pairing_start(&with_message(msg(7, text))), None, "{text:?}");
    }
    assert_eq!(pairing_start(&update()), None);
}

// readIntent

fn text(t: &str) -> TgMessage {
    TgMessage {
        from: None,
        ..msg(1, t)
    }
}

fn profile(name: &str) -> Intent {
    Intent::Profile { name: name.into() }
}

#[test]
fn reads_one_profile_name_or_link() {
    assert_eq!(read_intent(&text("nasa")), profile("nasa"));
    assert_eq!(read_intent(&text("@NASA")), profile("nasa"));
    assert_eq!(
        read_intent(&text("https://www.instagram.com/nasa/?igsh=x")),
        profile("nasa")
    );
    assert_eq!(read_intent(&text("nasa nasa")), profile("nasa"));
}

#[test]
fn reads_several_names_split_on_spaces_and_commas() {
    assert_eq!(
        read_intent(&text("nasa vercel, raycast")),
        Intent::Names {
            names: vec!["nasa".into(), "vercel".into(), "raycast".into()]
        }
    );
    // JS `\s` takes a no-break space and a BOM
    assert_eq!(
        read_intent(&text("nasa\u{a0}vercel\u{feff}raycast")),
        Intent::Names {
            names: vec!["nasa".into(), "vercel".into(), "raycast".into()]
        }
    );
}

#[test]
fn keeps_every_name_so_the_lists_own_check_refuses_too_many() {
    let names: Vec<String> = (0..1001).map(|i| format!("user{i}")).collect();
    assert_eq!(
        read_intent(&text(&names.join(" "))),
        Intent::Names { names }
    );
}

#[test]
fn reads_links_and_counts_saved_links() {
    let a = "https://youtu.be/aaaaaaaaaaa";
    let b = "https://www.youtube.com/watch?v=bbbbbbbbbbb";
    assert_eq!(
        read_intent(&text(&format!("{a}\n{b}"))),
        Intent::Links {
            urls: vec![a.into(), b.into()],
            saved: 0
        }
    );
    assert_eq!(
        read_intent(&text("https://www.instagram.com/demo.user/saved/")),
        Intent::Links {
            urls: vec![],
            saved: 1
        }
    );
    assert_eq!(
        read_intent(&text(&format!(
            "{a} https://www.instagram.com/demo.user/saved/"
        ))),
        Intent::Links {
            urls: vec![a.into()],
            saved: 1
        }
    );
    assert_eq!(
        read_intent(&text("HTTP://x.y/a.zip")),
        Intent::Links {
            urls: vec!["HTTP://x.y/a.zip".into()],
            saved: 0
        }
    );
}

#[test]
fn reads_commands_and_ignores_the_bot_suffix() {
    let command = |name| Intent::Command { name };
    assert_eq!(
        read_intent(&text("/status@turbo_bot")),
        command(Command::Status)
    );
    assert_eq!(read_intent(&text("/start")), command(Command::Start));
    assert_eq!(read_intent(&text("/LIST")), command(Command::List));
    assert_eq!(read_intent(&text("/help me")), command(Command::Help));
    assert_eq!(read_intent(&text("/stop")), command(Command::Stop));
    assert_eq!(read_intent(&text("/foo")), Intent::Unknown);
}

#[test]
fn calls_anything_else_unknown() {
    for t in [
        "hello there!",
        "nasa https://x.y/a.zip",
        "https://www.instagram.com/nasa/ https://x.y/a.zip",
        "   ",
        "",
    ] {
        assert_eq!(read_intent(&text(t)), Intent::Unknown, "{t:?}");
    }
}

#[test]
fn reads_documents() {
    let doc = |file_name: Option<&str>| TgMessage {
        text: None,
        document: Some(TgDocument {
            file_id: "F1".into(),
            file_name: file_name.map(String::from),
            file_size: Some(12),
            mime_type: None,
        }),
        ..text("")
    };
    assert_eq!(
        read_intent(&doc(Some("List.TXT"))),
        Intent::Document {
            file_id: "F1".into(),
            file_name: "List.TXT".into(),
            size: Some(12)
        }
    );
    assert_eq!(read_intent(&doc(Some("a.pdf"))), Intent::OtherFile);
    assert_eq!(read_intent(&doc(None)), Intent::OtherFile);
    let bare = TgMessage {
        text: None,
        ..text("")
    };
    assert_eq!(read_intent(&bare), Intent::OtherFile);
}

// the Bot API objects

#[test]
fn reads_updates_tolerantly() {
    let u: Update = serde_json::from_value(json!({
        "update_id": 7,
        "message": {
            "message_id": 3, "date": 1, "chat": {"id": 42, "type": "private", "first_name": "A"},
            "from": {"id": 42, "is_bot": false}, "text": "hi", "entities": []
        },
        "something_new": true
    }))
    .unwrap();
    assert_eq!(u.update_id, 7);
    assert_eq!(u.message.as_ref().unwrap().text.as_deref(), Some("hi"));
    assert_eq!(
        owner_update(&u, Some(42)),
        Some(OwnerUpdate::Message(u.message.clone().unwrap()))
    );
    // a chat type Telegram adds later is only text; a press without a message still reads
    let u: Update = serde_json::from_value(json!({
        "update_id": 8,
        "message": {"message_id": 3, "chat": {"id": 5, "type": "newkind"}},
    }))
    .unwrap();
    assert_eq!(
        u.message.unwrap().chat.chat_type.as_deref(),
        Some("newkind")
    );
    let u: Update = serde_json::from_value(json!({
        "update_id": 9,
        "callback_query": {"id": "q", "from": {"id": 5}, "chat_instance": "z", "data": "sa"},
    }))
    .unwrap();
    assert_eq!(u.callback_query.unwrap().data.as_deref(), Some("sa"));
    // ids past 32 bits
    let u: Update = serde_json::from_value(json!({
        "update_id": 9,
        "message": {"message_id": 3, "chat": {"id": -1_001_234_567_890i64, "type": "supergroup"}},
    }))
    .unwrap();
    assert_eq!(u.message.unwrap().chat.id, -1_001_234_567_890);
    // an odd edited message or channel post beside a press never makes the press unreadable
    let u: Update = serde_json::from_value(json!({
        "update_id": 10,
        "edited_message": {"message_id": "not a number"},
        "channel_post": 5,
        "callback_query": {"id": "q", "from": {"id": 42}, "data": "sa",
            "message": {"message_id": 3, "chat": {"id": 42, "type": "private"}}},
    }))
    .unwrap();
    assert!(matches!(
        owner_update(&u, Some(42)),
        Some(OwnerUpdate::Press { .. })
    ));
}

#[test]
fn an_update_without_the_fields_the_bot_needs_does_not_read() {
    // the bot loop moves its offset past these (they never reach the gate)
    for bad in [
        json!({"message": {"message_id": 1, "chat": {"id": 1}}}),
        json!({"update_id": 1, "message": {"chat": {"id": 1}}}),
        json!({"update_id": 1, "message": {"message_id": 1}}),
        json!({"update_id": 1, "message": {"message_id": 1, "chat": {"type": "private"}}}),
        json!({"update_id": 1, "callback_query": {"from": {"id": 1}}}),
        json!({"update_id": 1, "callback_query": {"id": "q"}}),
        json!({"update_id": 1, "message": {"message_id": 1, "chat": {"id": 1}, "document": {"file_name": "a.txt"}}}),
        json!({"update_id": 1.5}),
    ] {
        assert!(
            serde_json::from_value::<Update>(bad.clone()).is_err(),
            "{bad}"
        );
    }
}
