//! The bot's state file (TS `test/telegram/state.test.ts` and `bot-loop.test.ts` "bot state file") and the wire
//! types the app shows (TS `packages/shared/src/telegram.ts`), as golden JSON.

use std::time::Duration;

use serde_json::{Value, json};
use turbodl_core::store::JsonStore;
use turbodl_core::telegram::state::{
    BotStateFile, EMPTY_STATE, ListMessage, OpenJob, is_bot_state_file,
};
use turbodl_core::telegram::types::{
    CHAT_ID_PROBLEM, PAIRING_MS, TelegramPairResult, TelegramPairing, TelegramState,
    TelegramStatus, chat_id_problem,
};

fn job() -> Value {
    json!({"jobId": "job1", "chatId": 7, "messageId": 5, "kind": "file", "label": "example.com a.zip"})
}

fn with(base: Value, extra: Value) -> Value {
    let mut v = base;
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn empty() -> Value {
    json!({"botId": null, "offset": 0, "jobs": [], "list": null})
}

#[test]
fn takes_the_flags_an_open_job_may_carry() {
    let state = BotStateFile {
        bot_id: Some(1),
        jobs: vec![
            OpenJob {
                started: true,
                ..open_job()
            },
            OpenJob {
                started: true,
                ended: true,
                ..open_job()
            },
        ],
        ..EMPTY_STATE
    };
    let round = serde_json::to_value(&state).unwrap();
    assert!(is_bot_state_file(&round));
    assert_eq!(BotStateFile::from_json(&round), Some(state));
    assert!(is_bot_state_file(&with(empty(), json!({"jobs": [job()]}))));
}

fn open_job() -> OpenJob {
    OpenJob {
        job_id: "job1".into(),
        chat_id: 7,
        message_id: 5,
        kind: "file".into(),
        label: "example.com a.zip".into(),
        ended: false,
        started: false,
    }
}

#[test]
fn refuses_a_flag_that_isnt_true() {
    for flags in [
        json!({"started": false}),
        json!({"started": 1}),
        json!({"ended": false}),
        json!({"ended": "yes"}),
        json!({"ended": null}),
    ] {
        let state = with(empty(), json!({"jobs": [with(job(), flags.clone())]}));
        assert!(!is_bot_state_file(&state), "{flags}");
    }
}

#[test]
fn accepts_the_empty_state_and_rejects_other_shapes() {
    assert!(is_bot_state_file(
        &serde_json::to_value(&EMPTY_STATE).unwrap()
    ));
    assert!(is_bot_state_file(&json!({
        "botId": 1, "offset": 2, "jobs": [], "list": {"chatId": 1, "messageId": 2, "active": true}
    })));
    assert!(!is_bot_state_file(
        &json!({"botId": 1, "offset": "2", "jobs": [], "list": null})
    ));
    assert!(!is_bot_state_file(
        &json!({"botId": null, "offset": 0, "jobs": [{"jobId": 1}], "list": null})
    ));
    let j = json!({"jobId": "j", "chatId": 1, "messageId": 2, "kind": "file", "label": "x"});
    assert!(is_bot_state_file(&json!({
        "botId": 1, "offset": 2, "jobs": [j.clone(), with(j.clone(), json!({"jobId": "k", "ended": true}))], "list": null
    })));
    assert!(!is_bot_state_file(&json!({
        "botId": 1, "offset": 2, "jobs": [with(j.clone(), json!({"ended": "yes"}))], "list": null
    })));
    assert!(!is_bot_state_file(&Value::Null));
}

#[test]
fn reads_numbers_as_javascript_does() {
    // 2.0 is a whole number; unknown fields are left alone; a group chat's id is negative
    let v = json!({
        "botId": 1.0, "offset": 2.0, "extra": true,
        "jobs": [with(job(), json!({"chatId": -100, "kind": "somethingNew", "more": 1}))],
        "list": {"chatId": 1, "messageId": 2, "active": false}
    });
    let state = BotStateFile::from_json(&v).unwrap();
    assert_eq!(state.bot_id, Some(1));
    assert_eq!(state.offset, 2);
    assert_eq!(state.jobs[0].chat_id, -100);
    assert_eq!(state.jobs[0].kind, "somethingNew");
    assert_eq!(
        state.list,
        Some(ListMessage {
            chat_id: 1,
            message_id: 2,
            active: false
        })
    );
    for bad in [
        json!({"offset": -1}),
        json!({"offset": 1.5}),
        json!({"offset": 9_007_199_254_740_992u64}),
        json!({"botId": "1"}),
        json!({"jobs": {}}),
        json!({"list": []}),
        json!({"list": {"chatId": 1, "messageId": 2, "active": "yes"}}),
        json!({"list": {"chatId": 1.5, "messageId": 2, "active": true}}),
    ] {
        assert!(!is_bot_state_file(&with(empty(), bad.clone())), "{bad}");
    }
    // every field must be there: `list` and `botId` too
    for key in ["botId", "offset", "jobs", "list"] {
        let mut v = empty();
        v.as_object_mut().unwrap().remove(key);
        assert!(!is_bot_state_file(&v), "{key}");
    }
    assert!(!is_bot_state_file(&json!([])));
    for key in ["jobId", "chatId", "messageId", "kind", "label"] {
        let mut j = job();
        j.as_object_mut().unwrap().remove(key);
        assert!(
            !is_bot_state_file(&with(empty(), json!({"jobs": [j]}))),
            "{key}"
        );
    }
}

#[test]
fn the_state_file_is_written_as_the_ts_app_wrote_it() {
    let state = BotStateFile {
        bot_id: Some(424242),
        offset: 105,
        jobs: vec![
            open_job(),
            OpenJob {
                job_id: "job2".into(),
                kind: "instagramProfile".into(),
                label: "@nasa profile backup".into(),
                started: true,
                ended: true,
                ..open_job()
            },
        ],
        list: Some(ListMessage {
            chat_id: 7,
            message_id: 9,
            active: true,
        }),
    };
    assert_eq!(
        serde_json::to_string(&state).unwrap(),
        r#"{"botId":424242,"offset":105,"jobs":[{"jobId":"job1","chatId":7,"messageId":5,"kind":"file","label":"example.com a.zip"},{"jobId":"job2","chatId":7,"messageId":5,"kind":"instagramProfile","label":"@nasa profile backup","ended":true,"started":true}],"list":{"chatId":7,"messageId":9,"active":true}}"#
    );
    assert_eq!(
        serde_json::to_string(&EMPTY_STATE).unwrap(),
        r#"{"botId":null,"offset":0,"jobs":[],"list":null}"#
    );
    assert_eq!(BotStateFile::default(), EMPTY_STATE);
}

#[tokio::test]
async fn an_invalid_file_loads_as_the_empty_state() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("telegram-state.json");
    std::fs::write(&file, r#"{"botId":1,"offset":"2","jobs":[],"list":null}"#).unwrap();
    let store: JsonStore<BotStateFile> = JsonStore::new(&file, Duration::from_millis(10));
    assert_eq!(store.load(BotStateFile::default), EMPTY_STATE);
    std::fs::write(
        &file,
        r#"{"botId":3,"offset":4,"jobs":[],"list":null,"future":1}"#,
    )
    .unwrap();
    let state = store.load(BotStateFile::default);
    assert_eq!(state.bot_id, Some(3));
    assert_eq!(state.offset, 4);
}

// the wire types

#[test]
fn the_status_is_written_as_the_ts_app_wrote_it() {
    let bare = TelegramStatus {
        state: TelegramState::NoToken,
        token_set: false,
        bot: None,
        chat_id: None,
        enabled: false,
        pairing: None,
        paired_at: None,
        error: None,
    };
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"state":"noToken","tokenSet":false,"chatId":null,"enabled":false}"#
    );
    let full = TelegramStatus {
        state: TelegramState::Ok,
        token_set: true,
        bot: Some("turbodl_test_bot".into()),
        chat_id: Some(42),
        enabled: true,
        pairing: Some(TelegramPairing {
            code: "012345".into(),
            expires_at: 1_700_000_600_000,
        }),
        paired_at: Some(1_700_000_000_000),
        error: Some("Network error: <token>".into()),
    };
    assert_eq!(
        serde_json::to_string(&full).unwrap(),
        r#"{"state":"ok","tokenSet":true,"bot":"turbodl_test_bot","chatId":42,"enabled":true,"pairing":{"code":"012345","expiresAt":1700000600000},"pairedAt":1700000000000,"error":"Network error: <token>"}"#
    );
    let back: TelegramStatus =
        serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
    assert_eq!(back, full);
    let states: Vec<Value> = [
        TelegramState::Off,
        TelegramState::NoToken,
        TelegramState::Connecting,
        TelegramState::Ok,
        TelegramState::TokenRejected,
        TelegramState::TokenUnreadable,
        TelegramState::Conflict,
        TelegramState::Offline,
    ]
    .iter()
    .map(|s| serde_json::to_value(s).unwrap())
    .collect();
    assert_eq!(
        Value::Array(states),
        json!([
            "off",
            "noToken",
            "connecting",
            "ok",
            "tokenRejected",
            "tokenUnreadable",
            "conflict",
            "offline"
        ])
    );
}

#[test]
fn the_pair_result_is_written_as_the_ts_app_wrote_it() {
    let pairing = TelegramPairing {
        code: "000042".into(),
        expires_at: 600_000,
    };
    let paired = TelegramPairResult::Paired {
        bot: Some("b".into()),
        pairing: pairing.clone(),
    };
    assert_eq!(
        serde_json::to_string(&paired).unwrap(),
        r#"{"ok":true,"bot":"b","code":"000042","expiresAt":600000}"#
    );
    let nameless = TelegramPairResult::Paired { bot: None, pairing };
    assert_eq!(
        serde_json::to_string(&nameless).unwrap(),
        r#"{"ok":true,"code":"000042","expiresAt":600000}"#
    );
    let refused = TelegramPairResult::Refused {
        error: "Save the bot token first.".into(),
    };
    assert_eq!(
        serde_json::to_string(&refused).unwrap(),
        r#"{"ok":false,"error":"Save the bot token first."}"#
    );
    for v in [&paired, &nameless, &refused] {
        let back: TelegramPairResult =
            serde_json::from_str(&serde_json::to_string(v).unwrap()).unwrap();
        assert_eq!(&back, v);
    }
    assert!(serde_json::from_str::<TelegramPairResult>(r#"{"ok":true}"#).is_err());
    assert_eq!(PAIRING_MS, 600_000);
}

#[test]
fn a_chat_id_is_a_whole_number_above_0() {
    assert_eq!(CHAT_ID_PROBLEM, "A chat id is a whole number above 0.");
    for ok in [
        json!(1),
        json!(42.0),
        json!(1e3),
        json!(9_007_199_254_740_991u64),
    ] {
        assert_eq!(chat_id_problem(&ok), None, "{ok}");
    }
    for bad in [
        json!(0),
        json!(-5),
        json!(1.5),
        json!(9_007_199_254_740_992u64),
        json!("42"),
        json!(null),
        json!(true),
    ] {
        assert_eq!(chat_id_problem(&bad), Some(CHAT_ID_PROBLEM), "{bad}");
    }
}
