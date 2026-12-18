//! The list message the bot follows, and what it takes up again after a restart (TS
//! `test/telegram/bot-recovery.test.ts`), against the fake Telegram and a fake app over the real job registry. A list
//! change reaches the bot through its events task, so the TS asserts that read the state file in the same tick as
//! `listChanged` wait for it here; the debounce that never fires keeps them meaningful.

mod telegram_rig;

use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{Value, json};
use telegram_rig::{FakeApp, OWNER, Rig, edits_of, keyboard, list_view, settle};
use turbodl_core::instagram::profile_list::{ListRowState, ListState, ProfileListView};
use turbodl_core::jobs::job_record::JobOutcome;
use turbodl_core::jobs::model::JobProgress;
use turbodl_core::telegram::bot::TelegramBot;
use turbodl_core::telegram::texts::{
    LIST_CLOSED, RESTARTED_LINK, RESTARTED_PROFILE, RESTARTED_UNSTARTED, job_restarted_text,
    job_summary, job_text, list_restarted_text, list_text,
};
use turbodl_testkit::fake_telegram::FAKE_BOT_ID;

fn stop_list() -> Option<Value> {
    keyboard(&[&[("Stop", "sl")]])
}

fn continue_close() -> Option<Value> {
    keyboard(&[&[("Continue", "lc"), ("Close", "lx")]])
}

/// A list with its first `done` rows backed up.
fn list_with(state: ListState, done: usize) -> ProfileListView {
    let mut list = list_view(state, &["nasa", "vercel", "raycast"], "old");
    for (i, row) in list.rows.iter_mut().enumerate() {
        row.state = if i < done {
            ListRowState::Done
        } else {
            ListRowState::Waiting
        };
    }
    list.index = done;
    list
}

fn shown(list: &ProfileListView) -> String {
    list_text(list, 0)
}

fn progress(done: u64, total: Option<u64>) -> JobProgress {
    JobProgress {
        done,
        total,
        ..JobProgress::default()
    }
}

/// `/list` makes the list message the one the bot follows.
async fn show_list(rig: &Rig, app: &FakeApp, list: ProfileListView) -> i64 {
    app.set_list(Some(list));
    let count = rig.sent().len();
    rig.fake.text(OWNER, "/list");
    rig.until(|f| f.sent(Some(OWNER)).len() == count + 1).await;
    let id = rig.sent()[count].message_id;
    rig.until_state(|s| s["list"]["messageId"] == json!(id))
        .await;
    id
}

/// Sends text that opens a prompt and presses its Start; the prompt's message id.
async fn start_prompt(rig: &Rig, text: &str) -> i64 {
    let count = rig.sent().len();
    rig.fake.text(OWNER, text);
    rig.until(|f| f.sent(Some(OWNER)).len() == count + 1).await;
    let prompt = rig.sent()[count].clone();
    let start = telegram_rig::button(&prompt, "Start");
    rig.fake.press(OWNER, prompt.message_id, &start);
    prompt.message_id
}

/// A profile backup started from Telegram: the prompt message becomes the job's message.
async fn start_profile(rig: &Rig, app: &FakeApp, name: &str) -> i64 {
    let id = start_prompt(rig, name).await;
    rig.until_state(|s| {
        s["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["messageId"] == json!(id))
    })
    .await;
    assert!(!app.created().is_empty());
    id
}

fn jobs_len(state: &Value) -> usize {
    state["jobs"].as_array().map_or(0, Vec::len)
}

// --- following the list ---

#[tokio::test]
async fn list_changes_edit_the_list_message() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    let id = show_list(&rig, &app, list_with(ListState::Running, 0)).await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": id, "active": true})
    );

    let list = list_with(ListState::Waiting, 1);
    app.set_list(Some(list.clone()));
    bot.list_changed(Some(list.clone()));
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown(&list))
        .await;
    assert_eq!(rig.sent()[0].keyboard, stop_list());
    assert!(rig.sent()[0].text.contains("1/3 profiles"));

    // stopped by the owner in the app: the buttons change and the state file says it no longer goes on
    let list = list_with(ListState::Stopped, 1);
    bot.list_changed(Some(list.clone()));
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown(&list))
        .await;
    assert_eq!(rig.sent()[0].keyboard, continue_close());
    rig.until_state(|s| s["list"]["active"] == json!(false))
        .await;

    let list = list_with(ListState::SlowedDown, 1);
    bot.list_changed(Some(list.clone()));
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown(&list))
        .await;
    rig.until_state(|s| s["list"]["active"] == json!(true))
        .await;

    let list = list_with(ListState::Finished, 3);
    bot.list_changed(Some(list.clone()));
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown(&list))
        .await;
    assert_eq!(rig.sent()[0].keyboard, keyboard(&[&[("Close", "lx")]]));
    rig.until_state(|s| s["list"]["active"] == json!(false))
        .await;
    // every change went to the one list message
    assert_eq!(rig.sent().len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn the_lists_active_flag_is_on_disk_as_soon_as_it_changes() {
    let rig = Rig::new().await;
    rig.slow_store();
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    app.set_list(Some(list_with(ListState::Running, 0)));
    rig.fake.text(OWNER, "/list");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let id = rig.sent()[0].message_id;
    // the bot follows the message once its id comes back; that alone waits for the debounce
    settle().await;
    assert!(rig.state()["list"].is_null());

    bot.list_changed(Some(list_with(ListState::Stopped, 0)));
    rig.until_state(|s| s["list"] == json!({"chatId": OWNER, "messageId": id, "active": false}))
        .await;
    bot.list_changed(Some(list_with(ListState::Running, 0)));
    rig.until_state(|s| s["list"] == json!({"chatId": OWNER, "messageId": id, "active": true}))
        .await;
    rig.finish().await;
}

#[tokio::test]
async fn list_changes_wait_until_the_bot_has_recovered() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let first = rig.start(&app).await;
    let id = show_list(&rig, &app, list_with(ListState::Running, 0)).await;
    first.stop().await;

    // the next bot can't reach Telegram at first, and waits before it tries again
    rig.clock.hold();
    rig.fake.fail_next("getMe", 502, None);
    let gets = rig.calls("getMe");
    let bot = rig.bot(&app);
    bot.start();
    rig.until(|f| telegram_rig::calls_of(f, "getMe").len() == gets + 1)
        .await;
    let from = rig.fake.calls().len();
    let list = list_with(ListState::Stopped, 1);
    app.set_list(Some(list.clone()));
    bot.list_changed(Some(list.clone()));
    settle().await;
    assert_eq!(edits_of(&rig.fake, id, from), Vec::<Value>::new());
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": id, "active": true})
    );

    // once it is through, the message catches up with the list as it is now
    rig.clock.release();
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown(&list))
        .await;
    assert_eq!(rig.sent()[0].keyboard, continue_close());
    assert_eq!(edits_of(&rig.fake, id, from).len(), 1);
    rig.until_state(|s| s["list"]["active"] == json!(false))
        .await;
    // the same app run: no restart notice
    assert_eq!(rig.sent().len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_closed_list_says_so_and_is_forgotten() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    let id = show_list(&rig, &app, list_with(ListState::Finished, 3)).await;
    app.set_list(None);
    bot.list_changed(None);
    rig.until(|f| f.sent(Some(OWNER))[0].text == LIST_CLOSED)
        .await;
    assert_eq!(LIST_CLOSED, "The list was closed.");
    assert_eq!(rig.sent()[0].message_id, id);
    assert_eq!(rig.sent()[0].keyboard, None);
    rig.until_state(|s| s["list"].is_null()).await;

    // a list the bot doesn't follow changes nothing in the chat
    let edits = rig.calls("editMessageText");
    bot.list_changed(Some(list_with(ListState::Running, 0)));
    settle().await;
    assert_eq!(rig.calls("editMessageText"), edits);
    assert_eq!(rig.sent().len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_notice_is_sent_as_a_new_message() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    show_list(&rig, &app, list_with(ListState::Running, 0)).await;
    bot.list_notice("Profile list finished: 3 backed up, 0 skipped.");
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let notice = rig.sent()[1].clone();
    assert_eq!(
        notice.text,
        "Profile list finished: 3 backed up, 0 skipped."
    );
    assert_eq!(notice.keyboard, None);
    assert_eq!(notice.reply_to, None);

    // no bound chat: nobody to tell
    rig.host.bind(None);
    let sends = rig.calls("sendMessage");
    bot.list_notice("Profile list stopped: Instagram signed TurboDL out.");
    settle().await;
    assert_eq!(rig.calls("sendMessage"), sends);
    rig.finish().await;
}

/// A new list in place of a finished one leaves the finished list's words without its Close; the app tells the bot
/// of the new list before `start_list` answers (`early`), or only after.
async fn a_new_list_in_place_of_a_finished_one(early: bool) {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    // the app tells the bot of every change, of a list started from Telegram too
    let told: (Weak<FakeApp>, Weak<TelegramBot>) = (Arc::downgrade(&app), Arc::downgrade(&bot));
    *app.on_start_list.lock().unwrap() = Some(Box::new(move || {
        let (app, bot) = told.clone();
        if early {
            if let (Some(app), Some(bot)) = (app.upgrade(), bot.upgrade()) {
                bot.list_changed(app.list_now());
            }
        } else {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if let (Some(app), Some(bot)) = (app.upgrade(), bot.upgrade()) {
                    bot.list_changed(app.list_now());
                }
            });
        }
    }));
    let finished = list_with(ListState::Finished, 3);

    // started in the app: the finished list's message is no longer followed, and its Close would close the new list
    let first = show_list(&rig, &app, finished.clone()).await;
    let running = list_with(ListState::Running, 0);
    app.set_list(Some(running.clone()));
    bot.list_changed(Some(running));
    rig.until_state(|s| s["list"].is_null()).await;
    rig.until(|f| f.sent(Some(OWNER))[0].keyboard.is_none())
        .await;
    assert_eq!(rig.sent()[0].message_id, first);
    assert_eq!(rig.sent()[0].text, shown(&finished));

    // started from Telegram: the prompt becomes the new list's message
    let second = show_list(&rig, &app, finished.clone()).await;
    let prompt = start_prompt(&rig, "raycast vercel").await;
    rig.until_state(|s| s["list"]["messageId"] == json!(prompt))
        .await;
    let now = shown(&app.list_now().unwrap());
    rig.until(|f| f.sent(Some(OWNER))[2].text == now).await;
    assert_eq!(rig.sent()[2].keyboard, stop_list());
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": prompt, "active": true})
    );
    rig.until(|f| f.sent(Some(OWNER))[1].keyboard.is_none())
        .await;
    assert_eq!(rig.sent()[1].message_id, second);
    assert_eq!(rig.sent()[1].text, shown(&finished));
    settle().await;
    // the new list's message still has its Stop, and nothing else was sent
    assert_eq!(rig.sent()[2].keyboard, stop_list());
    assert_eq!(rig.sent().len(), 3);
    rig.finish().await;
}

#[tokio::test]
async fn a_new_list_in_place_of_a_finished_one_app_tells_before_start_list_answers() {
    a_new_list_in_place_of_a_finished_one(true).await;
}

#[tokio::test]
async fn a_new_list_in_place_of_a_finished_one_app_tells_only_after_start_list_answered() {
    a_new_list_in_place_of_a_finished_one(false).await;
}

#[tokio::test]
async fn list_again_moves_the_buttons_to_the_new_list_message() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    let first = show_list(&rig, &app, list_with(ListState::Running, 1)).await;
    assert_eq!(rig.sent()[0].keyboard, stop_list());
    let second = show_list(&rig, &app, list_with(ListState::Running, 1)).await;
    rig.until(|f| f.sent(Some(OWNER))[0].keyboard.is_none())
        .await;
    // the old message keeps the list's words, without a Stop that would act on whatever list comes next
    let sent = rig.sent();
    assert_eq!(sent[0].message_id, first);
    assert_eq!(sent[0].text, shown(&app.list_now().unwrap()));
    assert_eq!(sent[1].message_id, second);
    assert_eq!(sent[1].keyboard, stop_list());
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": second, "active": true})
    );

    // only the new message follows the list from now on
    let from = rig.fake.calls().len();
    let list = list_with(ListState::Stopped, 2);
    app.set_list(Some(list.clone()));
    bot.list_changed(Some(list.clone()));
    rig.until(|f| f.sent(Some(OWNER))[1].text == shown(&list))
        .await;
    assert_eq!(rig.sent()[1].keyboard, continue_close());
    settle().await;
    assert_eq!(edits_of(&rig.fake, first, from), Vec::<Value>::new());
    assert_eq!(rig.sent().len(), 2);
    rig.finish().await;
}

#[tokio::test]
async fn a_list_change_after_the_bot_stopped_keeps_the_list_active_for_the_restart_notice() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    show_list(&rig, &app, list_with(ListState::Running, 1)).await;
    bot.stop().await;
    // the app's quit stops the list after the bot
    bot.list_changed(Some(list_with(ListState::Stopped, 1)));
    bot.list_notice("Profile list stopped.");
    settle().await;
    assert_eq!(rig.state()["list"]["active"], json!(true));
    assert_eq!(rig.sent().len(), 1);
    rig.finish().await;
}

// --- after a restart ---

#[tokio::test]
async fn after_a_restart_a_profile_job_says_send_it_again() {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    let id = start_profile(&rig, &before, "nasa").await;
    rig.until(|f| f.sent(Some(OWNER))[0].text == "@nasa profile backup\nQueued")
        .await;
    first.stop().await;

    // a new app run: the job is gone; Telegram is down at first
    rig.fake.fail_next("getMe", 502, None);
    rig.start_after(&FakeApp::new(), true).await;
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let sent = rig.sent();
    assert_eq!(sent[0].message_id, id);
    assert_eq!(sent[0].text, job_restarted_text("@nasa profile backup"));
    assert_eq!(sent[0].text, "@nasa profile backup\nTurboDL restarted.");
    assert_eq!(sent[0].keyboard, None);
    assert_eq!(sent[0].reply_to, None);
    assert_eq!(sent[1].text, RESTARTED_PROFILE);
    assert_eq!(sent[1].keyboard, None);
    assert_eq!(sent[1].reply_to, Some(id));
    assert_eq!(
        RESTARTED_PROFILE,
        "TurboDL restarted before this finished. Send it again; it skips what it already saved."
    );
    rig.until_state(|s| jobs_len(s) == 0).await;
    // once, for all the retries of getMe
    settle().await;
    assert_eq!(rig.calls("getMe"), 3);
    assert_eq!(rig.sent().len(), 2);
    rig.finish().await;
}

#[tokio::test]
async fn after_a_restart_a_link_job_says_it_goes_on_and_never_send_it_again() {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until_state(|s| jobs_len(s) == 1).await;
    let record = before.record("job1");
    record.start();
    record.progress(JobProgress {
        done: 0,
        bytes: Some(512),
        total_bytes: Some(1024),
        speed: Some(256.0),
        ..JobProgress::default()
    });
    rig.until(|f| {
        f.sent(Some(OWNER))[0]
            .text
            .starts_with("example.com a.zip\nRunning")
    })
    .await;
    first.stop().await;
    let id = rig.sent()[0].message_id;

    rig.start_after(&FakeApp::new(), true).await;
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let sent = rig.sent();
    assert_eq!(sent[0].message_id, id);
    assert_eq!(sent[0].text, "example.com a.zip\nTurboDL restarted.");
    assert_eq!(sent[0].keyboard, None);
    assert_eq!(sent[1].text, RESTARTED_LINK);
    assert_eq!(sent[1].keyboard, None);
    assert_eq!(sent[1].reply_to, Some(id));
    for m in &sent {
        assert!(
            !m.text.to_lowercase().contains("send it again"),
            "{}",
            m.text
        );
    }
    rig.until_state(|s| jobs_len(s) == 0).await;
    rig.finish().await;
}

#[tokio::test]
async fn after_a_restart_a_link_job_that_never_got_under_way_says_send_it_again() {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    rig.fake
        .text(OWNER, "https://example.com/a.zip https://example.com/b.zip");
    rig.until_state(|s| jobs_len(s) == 2).await;
    // a resolves, b is still queued: neither has a file or any progress, so nothing of them is in the app's list
    let a = before.record("job1");
    a.start();
    a.progress(JobProgress {
        note: Some("Reading the page".into()),
        ..progress(0, None)
    });
    rig.until(|f| {
        f.sent(Some(OWNER))[0]
            .text
            .starts_with("example.com a.zip\nRunning")
    })
    .await;
    first.stop().await;
    let started: Vec<Value> = rig
        .open_jobs()
        .iter()
        .map(|j| j.get("started").cloned().unwrap_or(Value::Null))
        .collect();
    assert_eq!(started, [Value::Null, Value::Null]);
    let (id_a, id_b) = (rig.sent()[0].message_id, rig.sent()[1].message_id);

    rig.start_after(&FakeApp::new(), true).await;
    rig.until(|f| f.sent(Some(OWNER)).len() == 4).await;
    let sent = rig.sent();
    assert_eq!(sent[0].message_id, id_a);
    assert_eq!(sent[0].text, "example.com a.zip\nTurboDL restarted.");
    assert_eq!(sent[0].keyboard, None);
    assert_eq!(sent[1].message_id, id_b);
    assert_eq!(sent[1].text, "example.com b.zip\nTurboDL restarted.");
    assert_eq!(sent[1].keyboard, None);
    for (notice, id) in sent[2..].iter().zip([id_a, id_b]) {
        assert_eq!(notice.text, RESTARTED_UNSTARTED);
        assert_eq!(notice.keyboard, None);
        assert_eq!(notice.reply_to, Some(id));
    }
    assert_eq!(
        RESTARTED_UNSTARTED,
        "TurboDL restarted before this started. Send it again."
    );
    rig.until_state(|s| jobs_len(s) == 0).await;
    rig.finish().await;
}

#[tokio::test]
async fn after_a_restart_a_link_whose_download_was_queued_in_the_app_says_it_goes_on() {
    // D-T7(b): the download is in the app's list (one item to fetch, none yet) and resumes there
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until_state(|s| jobs_len(s) == 1).await;
    let record = before.record("job1");
    record.start();
    record.progress(progress(0, Some(1)));
    rig.until_state(|s| s["jobs"][0]["started"] == json!(true))
        .await;
    first.stop().await;
    let id = rig.sent()[0].message_id;

    rig.start_after(&FakeApp::new(), true).await;
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    assert_eq!(rig.sent()[1].text, RESTARTED_LINK);
    assert_eq!(rig.sent()[1].reply_to, Some(id));
    rig.finish().await;
}

#[tokio::test]
async fn a_jobs_first_file_or_progress_is_on_disk_at_once() {
    let rig = Rig::new().await;
    rig.slow_store();
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(
        OWNER,
        "https://example.com/a.zip https://example.com/b.zip https://example.com/c.zip",
    );
    rig.until(|f| f.sent(Some(OWNER)).len() == 3).await;
    settle().await;
    let (a, b, c) = (app.record("job1"), app.record("job2"), app.record("job3"));
    let started = |s: &Value| -> Vec<String> {
        s["jobs"]
            .as_array()
            .map(|jobs| {
                jobs.iter()
                    .filter(|j| j["started"] == json!(true))
                    .map(|j| j["jobId"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    // running, and progress without anything done yet, isn't under way
    a.start();
    a.progress(JobProgress {
        bytes: Some(0),
        ..progress(0, None)
    });
    settle().await;
    assert!(started(&rig.state()).is_empty());

    a.progress(JobProgress {
        bytes: Some(2048),
        total_bytes: Some(4096),
        ..progress(0, None)
    });
    rig.until_state(|s| started(s) == ["job1"]).await;
    b.start();
    b.progress(progress(1, Some(3)));
    rig.until_state(|s| started(s) == ["job1", "job2"]).await;
    c.start();
    c.file(Path::new("C:/dl/c.zip"), None);
    rig.until_state(|s| started(s) == ["job1", "job2", "job3"])
        .await;
    rig.finish().await;
}

#[tokio::test]
async fn after_a_restart_an_active_list_that_came_back_stopped_gets_continue_and_close() {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    let id = show_list(&rig, &before, list_with(ListState::Waiting, 1)).await;
    first.stop().await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": id, "active": true})
    );

    // the app turns the list it was running into a stopped one on start
    let after = FakeApp::new();
    let stopped = list_with(ListState::Stopped, 1);
    after.set_list(Some(stopped.clone()));
    let bot = rig.start_after(&after, true).await;
    rig.until(|f| {
        let sent = f.sent(Some(OWNER));
        sent.len() == 2 && sent[0].text == shown(&stopped)
    })
    .await;
    let sent = rig.sent();
    assert_eq!(sent[0].message_id, id);
    assert_eq!(sent[0].keyboard, continue_close());
    assert_eq!(sent[1].text, list_restarted_text(&stopped));
    assert_eq!(sent[1].keyboard, continue_close());
    assert_eq!(sent[1].reply_to, Some(id));
    assert_eq!(sent[1].text, "TurboDL restarted; the list stopped at 1/3.");
    rig.until_state(|s| s["list"]["active"] == json!(false))
        .await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": id, "active": false})
    );

    // the message still follows the list
    let running = list_with(ListState::Running, 1);
    after.set_list(Some(running.clone()));
    bot.list_changed(Some(running.clone()));
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown(&running))
        .await;
    assert_eq!(rig.sent()[0].keyboard, stop_list());
    assert_eq!(rig.sent().len(), 2);
    rig.finish().await;
}

#[tokio::test]
async fn a_list_stopped_by_the_owner_before_the_restart_gets_no_notice() {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    let id = show_list(&rig, &before, list_with(ListState::Running, 1)).await;
    let stopped = list_with(ListState::Stopped, 1);
    before.set_list(Some(stopped.clone()));
    first.list_changed(Some(stopped.clone()));
    rig.until_state(|s| s["list"]["active"] == json!(false))
        .await;
    first.stop().await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": id, "active": false})
    );

    let after = FakeApp::new();
    after.set_list(Some(stopped.clone()));
    let edits = rig.calls("editMessageText");
    let sends = rig.calls("sendMessage");
    rig.start_after(&after, true).await;
    // re-attached: the message is edited to what the app shows (unchanged here)
    rig.until(|f| telegram_rig::calls_of(f, "editMessageText").len() > edits)
        .await;
    settle().await;
    assert_eq!(rig.calls("sendMessage"), sends);
    assert_eq!(rig.sent().len(), 1);
    assert_eq!(rig.sent()[0].text, shown(&stopped));
    assert_eq!(rig.sent()[0].keyboard, continue_close());
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": id, "active": false})
    );
    rig.finish().await;
}

/// A list the app no longer has says it was closed and is forgotten: after a restart, or inside one app run (the
/// owner closed the list in the app's window while the bot was off).
async fn a_list_the_app_no_longer_has(after_app_start: bool) {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    let id = show_list(&rig, &before, list_with(ListState::Finished, 3)).await;
    first.stop().await;

    let app = if after_app_start {
        FakeApp::new()
    } else {
        before.clone()
    };
    app.set_list(None);
    let sends = rig.calls("sendMessage");
    let from = rig.fake.calls().len();
    rig.start_after(&app, after_app_start).await;
    rig.until(|f| f.sent(Some(OWNER))[0].text == LIST_CLOSED)
        .await;
    rig.until_state(|s| s["list"].is_null()).await;
    settle().await;
    assert_eq!(
        edits_of(&rig.fake, id, from),
        [
            json!({"chat_id": OWNER, "message_id": id, "text": LIST_CLOSED, "reply_markup": {"inline_keyboard": []}})
        ]
    );
    assert_eq!(rig.sent()[0].message_id, id);
    assert_eq!(rig.sent()[0].keyboard, None);
    assert_eq!(rig.calls("sendMessage"), sends);
    assert_eq!(rig.sent().len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_list_the_app_no_longer_has_says_it_was_closed_and_is_forgotten_after_a_restart() {
    a_list_the_app_no_longer_has(true).await;
}

#[tokio::test]
async fn a_list_the_app_no_longer_has_says_it_was_closed_and_is_forgotten_inside_one_app_run() {
    a_list_the_app_no_longer_has(false).await;
}

/// A job that ended before its summary went out only loses its Stop button, after a restart or inside one app run.
async fn a_job_that_ended_before_its_summary_went_out(after_app_start: bool) {
    let rig = Rig::new().await;
    // only the bot's flushes write the file: its end, and what the next bot recovered, are on disk at once
    rig.slow_store();
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let id = rig.sent()[0].message_id;
    // the bot stops before its final edit and summary go out: Telegram holds the first edit back for 30 s
    let slow_down = json!({
        "ok": false, "error_code": 429, "description": "Too Many Requests: retry after 30",
        "parameters": {"retry_after": 30}
    });
    rig.fake.fail_next("editMessageText", 429, Some(slow_down));
    let edits = rig.calls("editMessageText");
    let record = before.record("job1");
    record.start();
    record.file(Path::new("C:/dl/a.zip"), None);
    record.end(JobOutcome::done());
    rig.until(|f| telegram_rig::calls_of(f, "editMessageText").len() > edits)
        .await;
    rig.until_state(|s| s["jobs"][0]["ended"] == json!(true))
        .await;
    first.stop().await;
    assert_eq!(
        rig.state()["jobs"],
        json!([{"jobId": "job1", "chatId": OWNER, "messageId": id, "kind": "file", "label": "example.com a.zip", "started": true, "ended": true}])
    );
    let sent = rig.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].message_id, id);
    assert_eq!(sent[0].text, "example.com a.zip\nQueued");
    assert_eq!(sent[0].keyboard, keyboard(&[&[("Stop", "s:job1")]]));
    assert_eq!(sent[0].reply_to, None);

    let sends = rig.calls("sendMessage");
    let from = rig.fake.calls().len();
    let app = if after_app_start {
        FakeApp::new()
    } else {
        before.clone()
    };
    rig.start_after(&app, after_app_start).await;
    rig.until_state(|s| jobs_len(s) == 0).await;
    rig.until(|f| edits_of(f, id, from).len() == 1).await;
    settle().await;
    // its message is left without a live Stop button
    assert_eq!(
        edits_of(&rig.fake, id, from),
        [
            json!({"chat_id": OWNER, "message_id": id, "text": job_restarted_text("example.com a.zip"), "reply_markup": {"inline_keyboard": []}})
        ]
    );
    assert_eq!(rig.sent()[0].keyboard, None);
    // neither "restarted before this finished" nor a second summary
    assert_eq!(rig.calls("sendMessage"), sends);
    rig.finish().await;
}

#[tokio::test]
async fn a_job_that_ended_before_its_summary_went_out_only_loses_its_stop_button_after_a_restart() {
    a_job_that_ended_before_its_summary_went_out(true).await;
}

#[tokio::test]
async fn a_job_that_ended_before_its_summary_went_out_only_loses_its_stop_button_inside_one_app_run()
 {
    a_job_that_ended_before_its_summary_went_out(false).await;
}

#[tokio::test]
async fn a_bot_restart_inside_one_app_run_follows_its_jobs_again_and_sends_no_restart_notice() {
    a_bot_restart_inside_one_app_run().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bot_restart_inside_one_app_run_on_several_threads() {
    a_bot_restart_inside_one_app_run().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_list_in_place_of_a_finished_one_on_several_threads() {
    a_new_list_in_place_of_a_finished_one(true).await;
}

/// The jobs and the list of one app run, followed again by the next bot.
async fn a_bot_restart_inside_one_app_run() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let first = rig.start(&app).await;
    rig.fake.text(
        OWNER,
        "https://example.com/a.zip https://example.com/b.zip https://example.com/c.zip",
    );
    rig.until_state(|s| jobs_len(s) == 3).await;
    let (a, b) = (app.record("job1"), app.record("job2"));
    let list_id = show_list(&rig, &app, list_with(ListState::Running, 1)).await;
    first.stop().await;
    let (id_a, id_b) = (rig.sent()[0].message_id, rig.sent()[1].message_id);

    // while the bot was off: a ran on, b ended, c left the app's registry
    a.start();
    a.progress(progress(1, Some(4)));
    b.start();
    b.file(Path::new("C:/dl/b.zip"), None);
    b.end(JobOutcome::done());
    app.gone.lock().unwrap().insert("job3".into());

    rig.start(&app).await;
    // a is followed again: its message shows where it is now, with its Stop button
    let now = job_text(&a.view(), "example.com a.zip");
    rig.until(|f| f.sent(Some(OWNER))[0].text == now).await;
    assert_eq!(rig.sent()[0].keyboard, keyboard(&[&[("Stop", "s:job1")]]));
    // b ended: its summary comes now, as for any job the bot follows
    rig.until(|f| f.sent(Some(OWNER)).len() == 5).await;
    let sent = rig.sent();
    assert_eq!(sent[4].text, job_summary(&b.view(), "example.com b.zip", 0));
    assert_eq!(sent[4].reply_to, Some(id_b));
    // the list is followed again, without a notice
    assert_eq!(sent[3].message_id, list_id);
    assert_eq!(sent[3].text, shown(&app.list_now().unwrap()));
    assert_eq!(sent[3].keyboard, stop_list());
    rig.until_state(|s| jobs_len(s) == 1).await;
    // a made progress while the bot was off: followed again, it counts as under way
    assert_eq!(
        rig.state()["jobs"],
        json!([{"jobId": "job1", "chatId": OWNER, "messageId": id_a, "kind": "file", "label": "example.com a.zip", "started": true}])
    );
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": list_id, "active": true})
    );

    a.progress(progress(3, Some(4)));
    rig.until(|f| f.sent(Some(OWNER))[0].text == "example.com a.zip\nRunning\n3/4")
        .await;
    assert_eq!(a.followers(), 1);
    let all: Vec<String> = rig.sent().into_iter().map(|m| m.text).collect();
    assert!(!all.join("\n").contains("restarted"));
    // b's summary came once
    settle().await;
    assert_eq!(rig.sent().len(), 5);
    rig.finish().await;
}

#[tokio::test]
async fn recovery_never_writes_to_a_chat_that_is_no_longer_bound() {
    let rig = Rig::new().await;
    let before = FakeApp::new();
    let first = rig.start(&before).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until_state(|s| jobs_len(s) == 1).await;
    show_list(&rig, &before, list_with(ListState::Running, 1)).await;
    first.stop().await;

    // the owner paired another chat before the app came back
    rig.host.bind(Some(99));
    let after = FakeApp::new();
    after.set_list(Some(list_with(ListState::Stopped, 1)));
    let writes = || rig.calls("sendMessage") + rig.calls("editMessageText");
    let before_writes = writes();
    rig.start_after(&after, true).await;
    rig.until_state(|s| jobs_len(s) == 0 && s["list"].is_null())
        .await;
    settle().await;
    assert_eq!(writes(), before_writes);
    rig.finish().await;
}

#[tokio::test]
async fn a_state_from_another_bot_recovers_nothing() {
    let rig = Rig::new().await;
    std::fs::write(
        rig.dir.path().join("telegram-state.json"),
        json!({
            "botId": 1, "offset": 0,
            "jobs": [{"jobId": "gone", "chatId": OWNER, "messageId": 5, "kind": "instagramProfile", "label": "@nasa profile backup"}],
            "list": {"chatId": OWNER, "messageId": 6, "active": true}
        })
        .to_string(),
    )
    .unwrap();
    let after = FakeApp::new();
    after.set_list(Some(list_with(ListState::Stopped, 1)));
    rig.start_after(&after, true).await;
    settle().await;
    assert_eq!(rig.calls("sendMessage") + rig.calls("editMessageText"), 0);
    assert_eq!(
        rig.state(),
        json!({"botId": FAKE_BOT_ID, "offset": 0, "jobs": [], "list": null})
    );
    rig.finish().await;
}
