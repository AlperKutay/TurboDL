//! What the bound chat asks of the bot and how it follows the jobs it starts (TS `test/telegram/bot-owner.test.ts`),
//! against the fake Telegram and a fake app over the real job registry. The TS asserts that read the state file right
//! after a job's change wait for it here: a job's news reaches the bot through its task, not in the same tick.

mod telegram_rig;

use std::path::Path;

use serde_json::json;
use telegram_rig::{FakeApp, OWNER, Rig, a_list, button, keyboard, settle, ticked};
use turbodl_core::api::InstagramLoginResult;
use turbodl_core::instagram::options::{
    DEFAULT_SAVE_OPTIONS, JobOptions, ProfileSaveOptions, effective_save_options, save_job_options,
};
use turbodl_core::instagram::profile_list::{
    DEFAULT_LIST_WAIT, ListState, ListWait, parse_profile_list,
};
use turbodl_core::jobs::job_record::JobOutcome;
use turbodl_core::jobs::model::{JobProgress, JobRequest};
use turbodl_core::jobs::profile_lists::{ListStart, UNFINISHED};
use turbodl_core::telegram::texts::{
    EXPIRED, HELP, LabeledJob, NO_LIST, NOTHING_RUNNING, SAVED_REFUSED, SEND_SOMETHING, StatusInfo,
    job_final_text, job_summary, job_text, list_text, status_text,
};
use turbodl_testkit::fake_telegram::FAKE_TOKEN;

fn progress(done: u64, total: Option<u64>) -> JobProgress {
    JobProgress {
        done,
        total,
        ..JobProgress::default()
    }
}

/// Half a download: 512 of 1024 bytes at 256 B/s.
fn half_done() -> JobProgress {
    JobProgress {
        done: 0,
        bytes: Some(512),
        total_bytes: Some(1024),
        speed: Some(256.0),
        ..JobProgress::default()
    }
}

// --- profiles ---

#[tokio::test]
async fn a_username_opens_the_prompt_with_the_defaults() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    *app.save.lock().unwrap() = ProfileSaveOptions {
        posts: true,
        highlights: false,
        tagged: true,
        photos: true,
        videos: false,
    };
    app.signed_in_as("me");
    rig.start(&app).await;
    rig.fake.text(OWNER, "@NASA");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let sent = rig.sent();
    assert_eq!(
        sent[0].text,
        "@nasa — what should TurboDL save?\nSigned in as @me."
    );
    assert_eq!(ticked(&sent[0]), ["Posts", "Tagged", "Photos"]);

    // signed out, Tagged starts off whatever the settings say
    *app.instagram.lock().unwrap() = InstagramLoginResult {
        signed_in: false,
        username: None,
    };
    rig.fake.text(OWNER, "https://www.instagram.com/vercel/");
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let sent = rig.sent();
    assert_eq!(
        sent[1].text,
        "@vercel — what should TurboDL save?\nSigned out: Tagged needs a sign-in."
    );
    assert_eq!(ticked(&sent[1]), ["Posts", "Photos"]);
    assert!(app.created().is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn start_runs_the_profile_backup_with_the_chosen_options() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "nasa");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let prompt = rig.sent()[0].clone();
    assert_eq!(
        rig.press(prompt.message_id, &button(&prompt, "Highlights"))
            .await,
        None
    );
    assert_eq!(
        rig.press(prompt.message_id, &button(&prompt, "Videos"))
            .await,
        None
    );
    // each change shows on the prompt
    rig.until(|f| ticked(&f.sent(Some(OWNER))[0]) == ["Posts", "Photos"])
        .await;
    assert_eq!(
        rig.press(prompt.message_id, &button(&prompt, "Start"))
            .await,
        None
    );
    let chosen = ProfileSaveOptions {
        posts: true,
        highlights: false,
        tagged: false,
        photos: true,
        videos: false,
    };
    assert_eq!(
        app.created(),
        [JobRequest {
            url: "https://www.instagram.com/nasa/".into(),
            options: Some(save_job_options(&chosen)),
            ..JobRequest::default()
        }]
    );
    assert_eq!(
        app.created()[0].options,
        Some(JobOptions {
            videos: Some(false),
            ..JobOptions::default()
        })
    );
    rig.finish().await;
}

#[tokio::test]
async fn the_prompt_message_becomes_the_jobs_message_and_ends_with_a_summary_reply() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "nasa");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let id = rig.sent()[0].message_id;
    rig.press(id, &button(&rig.sent()[0], "Start")).await;
    let record = app.record("job1");
    let label = "@nasa profile backup";
    let queued = job_text(&record.view(), label);
    rig.until(|f| f.sent(Some(OWNER))[0].text == queued).await;
    assert_eq!(rig.sent()[0].text, format!("{label}\nQueued"));
    assert_eq!(rig.sent()[0].keyboard, keyboard(&[&[("Stop", "s:job1")]]));
    // followed while it runs
    rig.until_state(|s| s["jobs"].as_array().unwrap().len() == 1)
        .await;
    assert_eq!(
        rig.state()["jobs"],
        json!([{"jobId": "job1", "chatId": OWNER, "messageId": id, "kind": "instagramProfile", "label": label}])
    );

    record.start();
    record.progress(progress(3, Some(10)));
    let running = format!("{label}\nRunning\n3/10");
    rig.until(|f| f.sent(Some(OWNER))[0].text == running).await;
    record.file(Path::new("C:/dl/nasa/a.jpg"), Some(true));
    record.file(Path::new("C:/dl/nasa/b.jpg"), Some(true));
    record.file(Path::new("C:/dl/nasa/c.jpg"), None);
    record.end(JobOutcome::done());
    let last = record.view();
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let sent = rig.sent();
    assert_eq!(sent[0].message_id, id);
    assert_eq!(sent[0].text, job_final_text(&last, label, 2));
    assert_eq!(sent[0].keyboard, None);
    assert_eq!(sent[1].text, job_summary(&last, label, 2));
    assert_eq!(sent[1].reply_to, Some(id));
    assert_eq!(
        sent[1].text,
        format!("Done: {label} — 3 files saved (2 already there).\nFolder: C:/dl/nasa")
    );
    rig.until_state(|s| s["jobs"].as_array().unwrap().is_empty())
        .await;
    assert_eq!(record.followers(), 0);
    rig.finish().await;
}

// --- links ---

#[tokio::test]
async fn ten_links_make_ten_jobs_and_ten_summaries() {
    ten_links().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_links_make_ten_jobs_and_ten_summaries_on_several_threads() {
    ten_links().await;
}

async fn ten_links() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    let urls: Vec<String> = (1..=10)
        .map(|i| format!("https://files.example.com/pack/part{i}.zip"))
        .collect();
    let labels: Vec<String> = (1..=10)
        .map(|i| format!("files.example.com part{i}.zip"))
        .collect();
    let slow_down = json!({
        "ok": false, "error_code": 429, "description": "Too Many Requests: retry after 0",
        "parameters": {"retry_after": 0}
    });
    rig.fake
        .fail_next("sendMessage", 429, Some(slow_down.clone()));
    rig.fake.text(OWNER, &urls.join("\n"));
    rig.until_long(|f| f.sent(Some(OWNER)).len() == 10).await;
    assert_eq!(
        app.created(),
        urls.iter().map(JobRequest::url).collect::<Vec<_>>()
    );
    let sent = rig.sent();
    let texts: Vec<&str> = sent.iter().map(|m| m.text.as_str()).collect();
    let queued: Vec<String> = labels.iter().map(|l| format!("{l}\nQueued")).collect();
    assert_eq!(texts, queued);
    for (i, m) in sent.iter().enumerate() {
        assert_eq!(
            m.keyboard,
            keyboard(&[&[("Stop", &format!("s:job{}", i + 1))]])
        );
    }
    rig.until_state(|s| s["jobs"].as_array().unwrap().len() == 10)
        .await;

    // all of them run and end at once: a burst of edits, final edits and summaries, with Telegram asking to slow down
    rig.fake
        .fail_next("editMessageText", 429, Some(slow_down.clone()));
    rig.fake.fail_next("sendMessage", 429, Some(slow_down));
    for i in 1..=10 {
        let record = app.record(&format!("job{i}"));
        record.start();
        record.progress(half_done());
        record.file(Path::new(&format!("C:/dl/part{i}.zip")), None);
        record.end(JobOutcome::done());
    }
    rig.until_long(|f| f.sent(Some(OWNER)).len() == 20).await;
    let sent = rig.sent();
    let (messages, summaries) = sent.split_at(10);
    for (i, m) in messages.iter().enumerate() {
        let job = app.record(&format!("job{}", i + 1)).view();
        assert_eq!(m.text, job_final_text(&job, &labels[i], 0));
        assert_eq!(m.keyboard, None);
    }
    let mut replied: Vec<i64> = summaries.iter().map(|s| s.reply_to.unwrap()).collect();
    replied.sort();
    let mut ids: Vec<i64> = messages.iter().map(|m| m.message_id).collect();
    ids.sort();
    assert_eq!(replied, ids);
    for s in summaries {
        let part = s
            .text
            .strip_prefix("Done: files.example.com part")
            .and_then(|rest| rest.strip_suffix(".zip — 1 file saved.\nFolder: C:/dl"))
            .unwrap_or_else(|| panic!("{}", s.text));
        assert!(part.parse::<u32>().is_ok(), "{}", s.text);
    }
    rig.until_state(|s| s["jobs"].as_array().unwrap().is_empty())
        .await;
    rig.finish().await;
}

#[tokio::test]
async fn a_saved_link_is_refused_and_makes_no_job() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(
        OWNER,
        "https://www.instagram.com/me/saved/ https://www.instagram.com/me/saved/ https://example.com/a.zip",
    );
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    assert_eq!(rig.sent()[0].text, SAVED_REFUSED);
    assert_eq!(rig.sent()[1].text, "example.com a.zip\nQueued");
    assert_eq!(
        app.created(),
        [JobRequest::url("https://example.com/a.zip")]
    );

    rig.fake.text(OWNER, "https://www.instagram.com/me/saved/");
    rig.until(|f| f.sent(Some(OWNER)).len() == 3).await;
    assert_eq!(rig.sent()[2].text, SAVED_REFUSED);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(rig.sent().len(), 3);
    assert_eq!(app.created().len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_job_that_ended_before_the_bot_followed_it_still_gets_its_summary() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    app.end_at_once();
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let last = app.record("job1").view();
    assert_eq!(last.state, turbodl_core::jobs::model::JobState::Done);
    let sent = rig.sent();
    assert_eq!(sent[0].text, job_final_text(&last, "example.com a.zip", 0));
    assert_eq!(sent[0].keyboard, None);
    assert_eq!(
        sent[1].text,
        "Done: example.com a.zip — 1 file saved.\nFolder: C:/dl"
    );
    assert_eq!(sent[1].reply_to, Some(sent[0].message_id));
    rig.until_state(|s| s["offset"].as_i64() > Some(0) && s["jobs"].as_array().unwrap().is_empty())
        .await;
    rig.finish().await;
}

#[tokio::test]
async fn a_link_that_cant_start_says_why_and_the_others_still_start() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    *app.refuse.lock().unwrap() = Some(("broken".into(), "no runner for this".into()));
    rig.fake.text(
        OWNER,
        "https://example.com/broken.zip https://example.com/b.zip",
    );
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    assert_eq!(
        rig.sent()[0].text,
        "TurboDL couldn't start https://example.com/broken.zip: no runner for this"
    );
    assert_eq!(rig.sent()[1].text, "example.com b.zip\nQueued");
    rig.finish().await;
}

// --- lists ---

#[tokio::test]
async fn a_messy_txt_becomes_the_list_the_app_would_read() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    let content = "\u{FEFF}@Name\r\nhttps://www.instagram.com/vercel/\r\n\r\n  raycast  \r\n\r\nnot a profile!\r\n";
    rig.fake.document(OWNER, "LIST.TXT", content.as_bytes());
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let parsed = parse_profile_list(content);
    assert_eq!(parsed.usernames, ["name", "vercel", "raycast"]);
    assert_eq!(
        rig.sent()[0].text,
        "List: 3 profiles\n1 line wasn't a profile: not a profile!\nSigned out: Tagged needs a sign-in.\nWait between profiles: 2–5 min"
    );
    rig.press(rig.sent()[0].message_id, &button(&rig.sent()[0], "Start"))
        .await;
    assert_eq!(
        app.started(),
        [ListStart {
            name: "LIST".into(),
            usernames: parsed.usernames.clone(),
            options: effective_save_options(&DEFAULT_SAVE_OPTIONS, false),
            wait: DEFAULT_LIST_WAIT,
        }]
    );

    let many: Vec<String> = (0..1001).map(|i| format!("user{i}")).collect();
    rig.fake
        .document(OWNER, "many.txt", many.join("\n").as_bytes());
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    assert_eq!(
        rig.sent()[1].text,
        "A list can hold at most 1,000 profiles."
    );

    let downloads = rig.calls("getFile");
    rig.fake
        .document(OWNER, "big.txt", &vec![b'a'; 2 * 1024 * 1024]);
    rig.until(|f| f.sent(Some(OWNER)).len() == 3).await;
    assert_eq!(
        rig.sent()[2].text,
        "This file is too large for a list of profiles (over 1 MB)."
    );
    assert_eq!(rig.calls("getFile"), downloads);

    rig.fake.document(
        OWNER,
        "photo.txt",
        &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0xff, 0xd8,
        ],
    );
    rig.until(|f| f.sent(Some(OWNER)).len() == 4).await;
    assert_eq!(rig.sent()[3].text, "The list has no profiles.");
    assert_eq!(app.started().len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_txt_telegram_wont_hand_over_is_reported() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.fail_next("getFile", 400, None);
    rig.fake.document(OWNER, "list.txt", b"nasa\n");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(
        rig.sent()[0].text,
        "TurboDL couldn't get the file from Telegram; send it again."
    );
    let logs = rig.host.logs();
    assert!(
        logs.iter()
            .any(|l| l.starts_with("could not get list.txt: ")),
        "{logs:?}"
    );
    assert!(!logs.join("\n").contains(FAKE_TOKEN));
    rig.finish().await;
}

#[tokio::test]
async fn several_names_open_a_list_prompt() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "nasa vercel, raycast");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let prompt = rig.sent()[0].clone();
    assert_eq!(
        prompt.text,
        "List: 3 profiles\nSigned out: Tagged needs a sign-in.\nWait between profiles: 2–5 min"
    );
    rig.press(prompt.message_id, &button(&prompt, "Wait 2–5 min"))
        .await;
    rig.until(|f| {
        f.sent(Some(OWNER))[0]
            .text
            .ends_with("Wait between profiles: 1–3 min")
    })
    .await;
    rig.press(prompt.message_id, &button(&prompt, "Start"))
        .await;
    assert_eq!(
        app.started(),
        [ListStart {
            name: "Telegram list".into(),
            usernames: vec!["nasa".into(), "vercel".into(), "raycast".into()],
            options: effective_save_options(&DEFAULT_SAVE_OPTIONS, false),
            wait: ListWait { min: 1, max: 3 },
        }]
    );
    // the prompt message becomes the list message, the one the bot follows
    let shown = list_text(&app.list_now().unwrap(), 0);
    rig.until(|f| f.sent(Some(OWNER))[0].text == shown).await;
    assert_eq!(rig.sent()[0].keyboard, keyboard(&[&[("Stop", "sl")]]));
    rig.until_state(|s| !s["list"].is_null()).await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": prompt.message_id, "active": true})
    );

    // more names than a list holds get the app's refusal
    let many: Vec<String> = (0..1001).map(|i| format!("user{i}")).collect();
    rig.fake.text(OWNER, &many.join(" "));
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    assert_eq!(
        rig.sent()[1].text,
        "A list can hold at most 1,000 profiles."
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_second_list_while_one_is_there_offers_show_list() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    app.set_list(Some(a_list(ListState::Stopped)));
    rig.start(&app).await;
    rig.fake.text(OWNER, "raycast vercel");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let id = rig.sent()[0].message_id;
    rig.press(id, &button(&rig.sent()[0], "Start")).await;
    rig.until(|f| f.sent(Some(OWNER))[0].text == UNFINISHED)
        .await;
    assert_eq!(rig.sent()[0].keyboard, keyboard(&[&[("Show list", "lv")]]));
    assert_eq!(app.started().len(), 1);

    assert_eq!(rig.press(id, "lv").await, None);
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let shown = rig.sent()[1].clone();
    assert_eq!(shown.text, list_text(&app.list_now().unwrap(), 0));
    assert_eq!(
        shown.keyboard,
        keyboard(&[&[("Continue", "lc"), ("Close", "lx")]])
    );
    rig.until_state(|s| !s["list"].is_null()).await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": shown.message_id, "active": false})
    );

    // any other refusal is shown without buttons
    let refusal = "Waits are whole minutes from 0 to 1440, the most at least the least.";
    *app.start_refusal.lock().unwrap() = Some(refusal.into());
    rig.fake.text(OWNER, "raycast vercel");
    rig.until(|f| f.sent(Some(OWNER)).len() == 3).await;
    rig.press(rig.sent()[2].message_id, &button(&rig.sent()[2], "Start"))
        .await;
    rig.until(|f| f.sent(Some(OWNER))[2].text == refusal).await;
    assert_eq!(rig.sent()[2].keyboard, None);
    rig.finish().await;
}

#[tokio::test]
async fn list_sends_the_list_message_or_says_there_is_none() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "/list");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.sent()[0].text, NO_LIST);
    assert_eq!(rig.sent()[0].keyboard, None);

    app.set_list(Some(a_list(ListState::Running)));
    rig.fake.text(OWNER, "/list");
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let shown = rig.sent()[1].clone();
    assert_eq!(shown.text, list_text(&app.list_now().unwrap(), 0));
    assert_eq!(shown.keyboard, keyboard(&[&[("Stop", "sl")]]));
    rig.until_state(|s| !s["list"].is_null()).await;
    assert_eq!(
        rig.state()["list"],
        json!({"chatId": OWNER, "messageId": shown.message_id, "active": true})
    );
    rig.finish().await;
}

// --- stop and status ---

#[tokio::test]
async fn stop_on_a_job_message_cancels_it() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    app.record("job1").start();
    let id = rig.sent()[0].message_id;
    assert_eq!(rig.press(id, "s:job1").await, None);
    assert_eq!(app.cancelled(), ["job1"]);
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let sent = rig.sent();
    assert_eq!(sent[0].text, "example.com a.zip\nStopped.");
    assert_eq!(sent[0].keyboard, None);
    assert_eq!(sent[1].text, "Stopped: example.com a.zip");
    assert_eq!(sent[1].reply_to, Some(id));
    rig.finish().await;
}

#[tokio::test]
async fn stop_lists_running_jobs_and_stop_all_cancels_them_and_the_list() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "/stop");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    assert_eq!(rig.sent()[0].text, NOTHING_RUNNING);
    assert_eq!(rig.sent()[0].keyboard, None);

    app.set_list(Some(a_list(ListState::Waiting)));
    rig.fake
        .text(OWNER, "https://example.com/a.zip https://example.com/b.zip");
    rig.until(|f| f.sent(Some(OWNER)).len() == 3).await;
    rig.fake.text(OWNER, "/stop");
    rig.until(|f| f.sent(Some(OWNER)).len() == 4).await;
    let menu = rig.sent()[3].clone();
    assert_eq!(menu.text, "What should TurboDL stop?");
    assert_eq!(
        menu.keyboard,
        keyboard(&[
            &[("Stop example.com b.zip", "s:job2")],
            &[("Stop example.com a.zip", "s:job1")],
            &[("Stop list", "sl")],
            &[("Stop all", "sa")],
        ])
    );

    assert_eq!(rig.press(menu.message_id, "sa").await, None);
    let mut cancelled = app.cancelled();
    cancelled.sort();
    assert_eq!(cancelled, ["job1", "job2"]);
    let lists = app.clone();
    rig.until(|_| lists.list_calls().contains(&"stop")).await;
    rig.until(|f| f.sent(Some(OWNER)).len() == 6).await;
    let mut stopped: Vec<String> = rig.sent()[4..].iter().map(|m| m.text.clone()).collect();
    stopped.sort();
    assert_eq!(
        stopped,
        ["Stopped: example.com a.zip", "Stopped: example.com b.zip"]
    );

    // nothing left to stop
    rig.fake.text(OWNER, "/stop");
    rig.until(|f| f.sent(Some(OWNER)).len() == 7).await;
    assert_eq!(rig.sent()[6].text, NOTHING_RUNNING);
    rig.finish().await;
}

#[tokio::test]
async fn status_shows_the_sign_in_and_running_jobs() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    app.signed_in_as("me");
    rig.fake
        .text(OWNER, "https://example.com/a.zip https://example.com/b.zip");
    rig.until(|f| f.sent(Some(OWNER)).len() == 2).await;
    let a = app.record("job1");
    a.start();
    a.progress(half_done());
    app.record("job2").end(JobOutcome::done());
    app.set_list(Some(a_list(ListState::Running)));
    rig.until(|f| f.sent(Some(OWNER)).len() == 3).await;
    rig.fake.text(OWNER, "/status");
    rig.until(|f| f.sent(Some(OWNER)).len() == 4).await;
    let status = rig.sent()[3].text.clone();
    let instagram = app.instagram.lock().unwrap().clone();
    let list = app.list_now();
    let job = a.view();
    let jobs = [LabeledJob {
        label: "example.com a.zip",
        job: &job,
    }];
    assert_eq!(
        status,
        status_text(&StatusInfo {
            version: "0.10.0",
            instagram: &instagram,
            jobs: &jobs,
            list: list.as_ref(),
        })
    );
    assert!(status.contains("Instagram: signed in as @me"));
    assert!(status.contains("example.com a.zip - running"));
    assert!(!status.contains("b.zip"));
    rig.finish().await;
}

#[tokio::test]
async fn every_press_is_answered() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    *app.continue_result.lock().unwrap() = Err("The list is running.".into());
    *app.close_result.lock().unwrap() = Err("Stop the list first.".into());
    // a prompt from before a restart, a button the bot never made, a job that is gone
    assert_eq!(
        rig.press(1, "p:zzzz1:start").await.as_deref(),
        Some(EXPIRED)
    );
    assert_eq!(rig.press(1, "x").await.as_deref(), Some(EXPIRED));
    assert_eq!(rig.press(1, "s:nope").await, None);
    assert_eq!(rig.press(1, "sa").await, None);
    assert_eq!(rig.press(1, "sl").await, None);
    assert_eq!(
        rig.press(1, "lc").await.as_deref(),
        Some("The list is running.")
    );
    assert_eq!(
        rig.press(1, "lx").await.as_deref(),
        Some("Stop the list first.")
    );
    assert_eq!(rig.press(1, "lv").await.as_deref(), Some(NO_LIST));

    rig.fake.text(OWNER, "nasa");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    let prompt = rig.sent()[0].clone();
    let id = prompt.message_id;
    assert_eq!(
        rig.press(id, &button(&prompt, "Tagged")).await.as_deref(),
        Some("Tagged needs a sign-in.")
    );
    rig.press(id, &button(&prompt, "Posts")).await;
    rig.press(id, &button(&prompt, "Highlights")).await;
    assert_eq!(
        rig.press(id, &button(&prompt, "Start")).await.as_deref(),
        Some("Pick at least one of posts, highlights and tagged posts.")
    );
    assert_eq!(rig.press(id, &button(&prompt, "Cancel")).await, None);
    rig.until(|f| f.sent(Some(OWNER))[0].text == "Cancelled.")
        .await;
    assert_eq!(rig.sent()[0].keyboard, None);
    assert_eq!(
        rig.press(id, &button(&prompt, "Start")).await.as_deref(),
        Some(EXPIRED)
    );

    let answers = rig.answers();
    assert_eq!(answers.len(), 14);
    let ids: std::collections::HashSet<String> = answers
        .iter()
        .map(|a| a.body["callback_query_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 14);
    assert!(app.created().is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn commands_and_what_it_cant_read_get_the_help() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "/help");
    rig.fake.text(OWNER, "/start");
    rig.fake.text(OWNER, "what is this?");
    rig.fake.document(OWNER, "photo.jpg", &[0xff, 0xd8]);
    rig.until(|f| f.sent(Some(OWNER)).len() == 4).await;
    let texts: Vec<String> = rig.sent().into_iter().map(|m| m.text).collect();
    assert_eq!(texts, [HELP, HELP, HELP, SEND_SOMETHING]);
    rig.finish().await;
}

#[tokio::test]
async fn a_jobs_news_never_goes_to_a_chat_that_is_no_longer_bound() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until_state(|s| s["jobs"].as_array().unwrap().len() == 1)
        .await;
    let writes = || rig.calls("sendMessage") + rig.calls("editMessageText");
    let before = writes();
    // the owner paired another chat while the job ran
    rig.host.bind(Some(99));
    let record = app.record("job1");
    record.start();
    record.end(JobOutcome::done());
    settle().await;
    assert_eq!(writes(), before);
    assert_eq!(rig.sent()[0].text, "example.com a.zip\nQueued");
    rig.finish().await;
}

#[tokio::test]
async fn stopping_the_bot_stops_following_its_jobs() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until_state(|s| s["jobs"].as_array().unwrap().len() == 1)
        .await;
    let record = app.record("job1");
    assert_eq!(record.followers(), 1);
    bot.stop().await;
    assert_eq!(record.followers(), 0);
    let calls = rig.fake.calls().len();
    record.end(JobOutcome::done());
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(rig.fake.calls().len(), calls);
    // its message stays in the state file for the next start
    let ids: Vec<String> = rig
        .open_jobs()
        .iter()
        .map(|j| j["jobId"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, ["job1"]);
    // nothing went to another chat
    assert_eq!(rig.fake.sent(None).len(), rig.sent().len());
    rig.finish().await;
}

// --- D-T7(b): a link whose download is already in the app's list got under way ---

#[tokio::test]
async fn a_link_whose_download_is_queued_in_the_app_counts_as_started() {
    let rig = Rig::new().await;
    rig.slow_store();
    let app = FakeApp::new();
    rig.start(&app).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until(|f| f.sent(Some(OWNER)).len() == 1).await;
    settle().await;
    let record = app.record("job1");
    // resolving: nothing in the app's list yet
    record.start();
    record.progress(JobProgress {
        note: Some("Reading the page".into()),
        ..progress(0, None)
    });
    settle().await;
    assert!(rig.open_jobs().iter().all(|j| j.get("started").is_none()));
    // its download is queued in the manager: one of one, nothing done yet; on disk at once
    record.progress(progress(0, Some(1)));
    rig.until_state(|s| s["jobs"][0]["started"] == json!(true))
        .await;
    rig.finish().await;
}

/// Holds the bot where a job's entry goes into the state file until released (std sync: it parks a runtime thread).
struct Parked {
    parked: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
}

impl Parked {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            parked: std::sync::atomic::AtomicBool::new(false),
            released: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn hold(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.parked.swap(true, SeqCst) {
            return;
        }
        while !self.released.load(SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    async fn until_parked(&self) {
        for _ in 0..1000 {
            if self.parked.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("never parked");
    }

    fn release(&self) {
        self.released
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A link whose message just came back, its entry not yet in the state file, while the job's news is heard.
async fn news_while_the_entry_opens(end: bool) -> Rig {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    let parked = Parked::new();
    bot.on_job_opened({
        let parked = parked.clone();
        move |_| parked.hold()
    });
    rig.fake.text(OWNER, "https://example.com/a.zip");
    parked.until_parked().await;
    let record = app.record("job1");
    record.start();
    record.progress(progress(0, Some(1)));
    if end {
        // Telegram holds the first edit back: the summary can't go, so the entry must say the job ended
        let slow_down = json!({
            "ok": false, "error_code": 429, "description": "Too Many Requests: retry after 30",
            "parameters": {"retry_after": 30}
        });
        rig.fake.fail_next("editMessageText", 429, Some(slow_down));
        record.file(Path::new("C:/dl/a.zip"), None);
        record.end(JobOutcome::done());
    }
    // the events task has its chance to hear them now
    settle().await;
    parked.release();
    rig
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_start_heard_as_its_entry_opens_is_not_lost() {
    let rig = news_while_the_entry_opens(false).await;
    rig.until_state(|s| s["jobs"][0]["started"] == json!(true))
        .await;
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_end_heard_as_its_entry_opens_is_not_lost() {
    let rig = news_while_the_entry_opens(true).await;
    // on disk as ended and started, before its summary went: a restart won't call it unfinished
    rig.until_state(|s| {
        s["jobs"][0]["ended"] == json!(true) && s["jobs"][0]["started"] == json!(true)
    })
    .await;
    rig.finish().await;
}

#[tokio::test]
async fn a_jobs_end_still_queued_at_stop_is_marked_and_nothing_is_written_after() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    let bot = rig.start(&app).await;
    rig.fake.text(OWNER, "https://example.com/a.zip");
    rig.until_state(|s| s["jobs"].as_array().unwrap().len() == 1)
        .await;
    let record = app.record("job1");
    // its end is still on its way to the bot when the app's quit stops the bot
    record.start();
    record.end(JobOutcome::done());
    bot.stop().await;
    assert_eq!(rig.state()["jobs"][0]["ended"], json!(true));
    // the stopped bot never writes the state again (the next bot shares the file)
    let file = rig.dir.path().join("telegram-state.json");
    std::fs::remove_file(&file).unwrap();
    settle().await;
    assert!(!file.exists());
    rig.finish().await;
}

#[tokio::test]
async fn a_button_whose_handling_panics_is_still_answered_with_why() {
    let rig = Rig::new().await;
    let app = FakeApp::new();
    rig.start(&app).await;
    *app.continue_panics.lock().unwrap() = Some("the app broke");
    assert_eq!(rig.press(1, "lc").await.as_deref(), Some("the app broke"));
    assert!(
        rig.host
            .logs()
            .contains(&"button lc failed: the app broke".to_string()),
        "{:?}",
        rig.host.logs()
    );
    rig.finish().await;
}
