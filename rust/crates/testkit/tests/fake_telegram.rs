//! The fake Telegram Bot API itself: its hold, offsets, edits, failures, tokens and poll counter.

use std::time::{Duration, Instant};

use reqwest::Client;
use serde_json::{Value, json};
use turbodl_testkit::fake_telegram::{FAKE_BOT_ID, FAKE_BOT_NAME, FAKE_TOKEN, FakeTelegram};

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

async fn call(fake: &FakeTelegram, token: &str, method: &str, body: Value) -> (u16, Value) {
    let res = client()
        .post(format!("{}/bot{token}/{method}", fake.url()))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (
        status,
        serde_json::from_slice(&res.bytes().await.unwrap()).unwrap(),
    )
}

async fn api(fake: &FakeTelegram, method: &str, body: Value) -> (u16, Value) {
    call(fake, FAKE_TOKEN, method, body).await
}

#[tokio::test]
async fn answers_get_me_and_refuses_other_tokens_and_paths() {
    let fake = FakeTelegram::start().await;
    let (status, reply) = api(&fake, "getMe", json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["id"], FAKE_BOT_ID);
    assert_eq!(reply["result"]["username"], FAKE_BOT_NAME);
    let (status, reply) = call(&fake, "1:other", "getMe", json!({})).await;
    assert_eq!(status, 401);
    assert_eq!(
        reply,
        json!({"ok": false, "error_code": 401, "description": "Unauthorized"})
    );
    assert_eq!(api(&fake, "noSuchMethod", json!({})).await.0, 404);
    let res = client()
        .get(format!("{}/bot{FAKE_TOKEN}/getMe", fake.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 404);
    // only the authorised calls are logged
    let methods: Vec<String> = fake.calls().into_iter().map(|c| c.method).collect();
    assert_eq!(methods, ["getMe", "noSuchMethod"]);
    let res = client()
        .post(format!("{}/bot{FAKE_TOKEN}/getMe", fake.url()))
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 400);
    fake.close().await;
}

#[tokio::test]
async fn a_second_token_is_taken_once_accepted() {
    let fake = FakeTelegram::start().await;
    assert_eq!(fake.token(), FAKE_TOKEN);
    assert_eq!(
        call(&fake, "434343:second-fake-token", "getMe", json!({}))
            .await
            .0,
        401
    );
    fake.accept_token("434343:second-fake-token");
    assert_eq!(
        call(&fake, "434343:second-fake-token", "getMe", json!({}))
            .await
            .0,
        200
    );
    assert_eq!(api(&fake, "getMe", json!({})).await.0, 200);
    fake.close().await;
}

#[tokio::test]
async fn holds_a_poll_until_an_update_comes_for_at_most_a_second() {
    let fake = FakeTelegram::start().await;
    let started = Instant::now();
    let (_, reply) = api(&fake, "getUpdates", json!({"offset": 0, "timeout": 50})).await;
    let held = started.elapsed();
    assert_eq!(reply, json!({"ok": true, "result": []}));
    assert!(held >= Duration::from_millis(900), "{held:?}");
    assert!(held < Duration::from_secs(3), "{held:?}");
    // no timeout: no hold
    let started = Instant::now();
    api(&fake, "getUpdates", json!({})).await;
    assert!(started.elapsed() < Duration::from_millis(500));
    // an update pushed while it waits answers it at once
    let started = Instant::now();
    let (_, reply) = tokio::join!(api(&fake, "getUpdates", json!({"timeout": 50})), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        fake.text(7, "hi");
    })
    .0;
    assert!(started.elapsed() < Duration::from_millis(800));
    let updates = reply["result"].as_array().unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["update_id"], 101);
    assert_eq!(updates[0]["message"]["message_id"], 1001);
    assert_eq!(
        updates[0]["message"]["chat"],
        json!({"id": 7, "type": "private"})
    );
    assert_eq!(updates[0]["message"]["from"], json!({"id": 7}));
    assert_eq!(updates[0]["message"]["text"], "hi");
    fake.close().await;
}

#[tokio::test]
async fn an_offset_drops_the_updates_below_it() {
    let fake = FakeTelegram::start().await;
    fake.text(1, "a");
    fake.text(1, "b");
    let (_, first) = api(&fake, "getUpdates", json!({"offset": 0})).await;
    let first = first["result"].as_array().unwrap().clone();
    assert_eq!(first.len(), 2);
    let next = first[0]["update_id"].as_i64().unwrap() + 1;
    let (_, rest) = api(&fake, "getUpdates", json!({"offset": next})).await;
    let texts: Vec<&Value> = rest["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| &u["message"]["text"])
        .collect();
    assert_eq!(texts, [&json!("b")]);
    // gone for good, as Telegram forgets them
    let (_, again) = api(&fake, "getUpdates", json!({"offset": 0})).await;
    assert_eq!(again["result"].as_array().unwrap().len(), 1);
    fake.close().await;
}

#[tokio::test]
async fn ids_go_on_from_101_and_1001_and_a_press_takes_two_update_ids() {
    let fake = FakeTelegram::start().await;
    fake.text_in(-5, "hi", "group");
    fake.press(7, 1001, "sa");
    fake.press_from(7, 1001, "sl", 99);
    let (_, sent) = api(&fake, "sendMessage", json!({"chat_id": 7, "text": "x"})).await;
    assert_eq!(sent["result"]["message_id"], 1002);
    let (_, reply) = api(&fake, "getUpdates", json!({})).await;
    let updates = reply["result"].as_array().unwrap();
    let ids: Vec<i64> = updates
        .iter()
        .map(|u| u["update_id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [101, 103, 105]);
    assert_eq!(
        updates[0]["message"]["chat"],
        json!({"id": -5, "type": "group"})
    );
    assert_eq!(updates[1]["callback_query"]["id"], "cb102");
    assert_eq!(updates[1]["callback_query"]["from"]["id"], 7);
    assert_eq!(updates[1]["callback_query"]["data"], "sa");
    assert_eq!(updates[1]["callback_query"]["message"]["message_id"], 1001);
    assert_eq!(
        updates[1]["callback_query"]["message"]["chat"],
        json!({"id": 7, "type": "private"})
    );
    assert_eq!(updates[2]["callback_query"]["from"]["id"], 99);
    fake.close().await;
}

#[tokio::test]
async fn edits_change_the_sent_message_or_say_why_not() {
    let fake = FakeTelegram::start().await;
    let keyboard = json!([[{"text": "A", "callback_data": "a"}]]);
    let (_, sent) = api(
        &fake,
        "sendMessage",
        json!({"chat_id": 7, "text": "one", "reply_markup": {"inline_keyboard": keyboard}, "reply_parameters": {"message_id": 5, "allow_sending_without_reply": true}}),
    )
    .await;
    let id = sent["result"]["message_id"].as_i64().unwrap();
    assert_eq!(sent["result"]["chat"], json!({"id": 7, "type": "private"}));
    assert_eq!(fake.sent(Some(7))[0].keyboard, Some(keyboard.clone()));
    assert_eq!(fake.sent(Some(7))[0].reply_to, Some(5));
    // the same text and keyboard: not modified
    let (status, reply) = api(
        &fake,
        "editMessageText",
        json!({"chat_id": 7, "message_id": id, "text": "one", "reply_markup": {"inline_keyboard": keyboard}}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(reply["description"], "Bad Request: message is not modified");
    // an empty keyboard takes the buttons away
    let (status, _) = api(
        &fake,
        "editMessageText",
        json!({"chat_id": 7, "message_id": id, "text": "one", "reply_markup": {"inline_keyboard": []}}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(fake.sent(Some(7))[0].keyboard, None);
    assert_eq!(fake.sent(Some(7))[0].text, "one");
    api(
        &fake,
        "editMessageText",
        json!({"chat_id": 7, "message_id": id, "text": "two"}),
    )
    .await;
    assert_eq!(fake.sent(None)[0].text, "two");
    assert_eq!(fake.sent(Some(8)), []);
    let (status, reply) = api(
        &fake,
        "editMessageText",
        json!({"chat_id": 7, "message_id": id + 999, "text": "x"}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(
        reply["description"],
        "Bad Request: message to edit not found"
    );
    // another chat's message is not found either
    assert_eq!(
        api(
            &fake,
            "editMessageText",
            json!({"chat_id": 8, "message_id": id, "text": "x"})
        )
        .await
        .0,
        400
    );
    fake.close().await;
}

#[tokio::test]
async fn fail_next_answers_one_call_with_the_status() {
    let fake = FakeTelegram::start().await;
    fake.fail_next("sendMessage", 429, Some(json!({"ok": false, "error_code": 429, "description": "Too Many Requests", "parameters": {"retry_after": 7}})));
    fake.fail_next("sendMessage", 409, None);
    let (status, reply) = api(&fake, "sendMessage", json!({"chat_id": 1, "text": "x"})).await;
    assert_eq!(status, 429);
    assert_eq!(reply["parameters"]["retry_after"], 7);
    let (status, reply) = api(&fake, "sendMessage", json!({"chat_id": 1, "text": "x"})).await;
    assert_eq!(status, 409);
    assert_eq!(
        reply,
        json!({"ok": false, "error_code": 409, "description": "Conflict: terminated by other getUpdates request"})
    );
    assert_eq!(
        api(&fake, "sendMessage", json!({"chat_id": 1, "text": "x"}))
            .await
            .0,
        200
    );
    // a failed call is still logged, and only one message was sent
    assert_eq!(fake.calls().len(), 3);
    assert_eq!(fake.sent(None).len(), 1);
    fake.fail_next("getMe", 502, None);
    assert_eq!(
        api(&fake, "getMe", json!({})).await,
        (
            502,
            json!({"ok": false, "error_code": 502, "description": "Error"})
        )
    );
    fake.close().await;
}

#[tokio::test]
async fn hands_out_a_document() {
    let fake = FakeTelegram::start().await;
    fake.document(7, "my list.txt", b"nasa\n");
    let (_, reply) = api(&fake, "getUpdates", json!({})).await;
    let doc = &reply["result"][0]["message"]["document"];
    assert_eq!(doc["file_name"], "my list.txt");
    assert_eq!(doc["file_size"], 5);
    let (_, file) = api(&fake, "getFile", json!({"file_id": doc["file_id"]})).await;
    assert_eq!(file["result"]["file_size"], 5);
    let path = file["result"]["file_path"].as_str().unwrap();
    assert_eq!(path, "documents/file1/my list.txt");
    let res = client()
        .get(format!("{}/file/bot{FAKE_TOKEN}/{path}", fake.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"nasa\n");
    let (status, reply) = api(&fake, "getFile", json!({"file_id": "nope"})).await;
    assert_eq!(status, 400);
    assert_eq!(reply["description"], "Bad Request: wrong file_id");
    let res = client()
        .get(format!("{}/file/bot1:other/{path}", fake.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 404);
    fake.close().await;
}

#[tokio::test]
async fn counts_the_polls_open_at_once_and_a_client_that_leaves_ends_its_poll() {
    let fake = FakeTelegram::start().await;
    assert_eq!(fake.max_open_polls(), 0);
    tokio::join!(
        api(&fake, "getUpdates", json!({"timeout": 1})),
        api(&fake, "getUpdates", json!({"timeout": 1})),
    );
    assert_eq!(fake.max_open_polls(), 2);
    assert_eq!(fake.open_polls(), 0);
    // a poll whose client goes away is no longer open, long before its hold would end: the hold ends a second after
    // the fake got the poll, which is after `started`, so a poll still open until then fails the check below
    let started = Instant::now();
    let leaving = tokio::spawn({
        let url = format!("{}/bot{FAKE_TOKEN}/getUpdates", fake.url());
        async move {
            client()
                .post(url)
                .body(json!({"timeout": 1}).to_string())
                .send()
                .await
        }
    });
    fake.wait_for(|f| f.open_polls() == 1, Duration::from_secs(1))
        .await;
    leaving.abort();
    fake.wait_for(|f| f.open_polls() == 0, Duration::from_secs(2))
        .await;
    let ended = started.elapsed();
    assert!(
        ended < Duration::from_millis(800),
        "the poll ended only with its hold ({ended:?})"
    );
    fake.close().await;
}

#[tokio::test]
async fn close_ends_a_held_poll_and_refuses_new_calls() {
    let fake = FakeTelegram::start().await;
    let url = fake.url().to_string();
    let held = tokio::spawn({
        let url = format!("{url}/bot{FAKE_TOKEN}/getUpdates");
        async move {
            client()
                .post(url)
                .body(json!({"timeout": 1}).to_string())
                .send()
                .await
        }
    });
    fake.wait_for(|f| f.open_polls() == 1, Duration::from_secs(1))
        .await;
    let started = Instant::now();
    fake.close().await;
    assert!(held.await.unwrap().is_err());
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(
        client()
            .post(format!("{url}/bot{FAKE_TOKEN}/getMe"))
            .send()
            .await
            .is_err()
    );
}

#[tokio::test]
#[should_panic(expected = "waitFor timed out")]
async fn wait_for_gives_up() {
    let fake = FakeTelegram::start().await;
    fake.wait_for(|f| !f.sent(None).is_empty(), Duration::from_millis(50))
        .await;
}
