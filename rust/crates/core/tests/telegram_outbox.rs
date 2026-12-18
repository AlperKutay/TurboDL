//! The outbox (TS `test/telegram/outbox.test.ts`), every case, against a fake API and a manual clock: a wait jumps the
//! clock forward at once, as the TS fake's `clock += ms` does.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::future::{BoxFuture, join_all};
use tokio_util::sync::CancellationToken;
use turbodl_core::telegram::bot_api::{TelegramError, TelegramErrorKind};
use turbodl_core::telegram::outbox::{
    EDIT_EVERY_MS, GAP_MS, Outbox, OutboxApi, OutboxEnv, SendOpts,
};
use turbodl_core::telegram::types::{InlineButton, Keyboard};

use TelegramErrorKind::*;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    at: i64,
    method: &'static str,
    chat_id: i64,
    message_id: Option<i64>,
    text: String,
    keyboard: Option<Keyboard>,
    reply_to: Option<i64>,
}

/// The fake API and the manual clock of the TS test's `beforeEach`.
struct Rig {
    clock: AtomicI64,
    calls: Mutex<Vec<Call>>,
    logs: Mutex<Vec<String>>,
    next_id: AtomicI64,
    /// Errors for the next calls, in order (None lets a call through).
    failures: Mutex<VecDeque<Option<TelegramError>>>,
    /// Every n-th API call (retries counted) answers 429.
    rate_limit_every: AtomicUsize,
    attempts: AtomicUsize,
}

fn fail_with(kind: TelegramErrorKind, retry_after: Option<u64>, unsent: bool) -> TelegramError {
    TelegramError {
        kind,
        message: format!("{} error", kind.name()),
        retry_after,
        unsent,
    }
}

fn fail(kind: TelegramErrorKind) -> TelegramError {
    fail_with(kind, None, false)
}

fn keyboard(text: &str, data: &str) -> Keyboard {
    vec![vec![InlineButton::new(text, data)]]
}

fn plain() -> SendOpts {
    SendOpts::default()
}

impl Rig {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            clock: AtomicI64::new(1_000_000),
            calls: Mutex::default(),
            logs: Mutex::default(),
            next_id: AtomicI64::new(100),
            failures: Mutex::default(),
            rate_limit_every: AtomicUsize::new(0),
            attempts: AtomicUsize::new(0),
        })
    }

    fn outbox(self: &Arc<Self>) -> Outbox {
        Outbox::new(self.clone(), self.clone())
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn fail_next(&self, failures: impl IntoIterator<Item = TelegramError>) {
        self.failures
            .lock()
            .unwrap()
            .extend(failures.into_iter().map(Some));
    }

    fn failures_left(&self) -> usize {
        self.failures.lock().unwrap().len()
    }

    fn maybe_fail(&self) -> Result<(), TelegramError> {
        let attempts = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        let every = self.rate_limit_every.load(Ordering::SeqCst);
        if every != 0 && attempts.is_multiple_of(every) {
            return Err(fail_with(RateLimited, Some(3), false));
        }
        match self.failures.lock().unwrap().pop_front() {
            Some(Some(err)) => Err(err),
            _ => Ok(()),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn texts(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.text).collect()
    }

    fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }

    fn record(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }
}

#[async_trait]
impl OutboxApi for Rig {
    async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
        reply_to: Option<i64>,
    ) -> Result<i64, TelegramError> {
        self.maybe_fail()?;
        self.record(Call {
            at: self.now(),
            method: "send",
            chat_id,
            message_id: None,
            text: text.to_string(),
            keyboard: keyboard.cloned(),
            reply_to,
        });
        Ok(self.next_id.fetch_add(1, Ordering::SeqCst))
    }

    async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        keyboard: Option<&Keyboard>,
    ) -> Result<(), TelegramError> {
        self.maybe_fail()?;
        self.record(Call {
            at: self.now(),
            method: "edit",
            chat_id,
            message_id: Some(message_id),
            text: text.to_string(),
            keyboard: keyboard.cloned(),
            reply_to: None,
        });
        Ok(())
    }
}

impl OutboxEnv for Rig {
    fn now(&self) -> i64 {
        Rig::now(self)
    }

    fn wait(&self, ms: u64) -> BoxFuture<'static, Result<(), String>> {
        // a fake clock: waiting jumps it forward
        self.clock.fetch_add(ms as i64, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn log(&self, text: &str) {
        self.logs.lock().unwrap().push(text.to_string());
    }
}

type SendFn = dyn Fn(i64, &str) -> Result<i64, TelegramError> + Send + Sync;
type EditFn = dyn Fn(i64, i64, &str) -> Result<(), TelegramError> + Send + Sync;
type WaitFn = dyn Fn(u64) -> BoxFuture<'static, Result<(), String>> + Send + Sync;
type LogFn = dyn Fn(&str) + Send + Sync;

/// An API made of closures, for the cases that need their own.
struct FnApi {
    send: Box<SendFn>,
    edit: Box<EditFn>,
}

#[async_trait]
impl OutboxApi for FnApi {
    async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        _keyboard: Option<&Keyboard>,
        _reply_to: Option<i64>,
    ) -> Result<i64, TelegramError> {
        (self.send)(chat_id, text)
    }

    async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        _keyboard: Option<&Keyboard>,
    ) -> Result<(), TelegramError> {
        (self.edit)(chat_id, message_id, text)
    }
}

/// A clock and logger made of closures; `now` reads the rig's clock.
struct FnEnv {
    rig: Arc<Rig>,
    wait: Box<WaitFn>,
    log: Box<LogFn>,
}

impl OutboxEnv for FnEnv {
    fn now(&self) -> i64 {
        self.rig.now()
    }

    fn wait(&self, ms: u64) -> BoxFuture<'static, Result<(), String>> {
        (self.wait)(ms)
    }

    fn log(&self, text: &str) {
        (self.log)(text)
    }
}

/// Lets the outbox's worker run until `done` holds (the TS tests' `setTimeout(r, 0)`); nothing here waits on time.
async fn until(done: impl Fn() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the outbox never got there");
}

/// Lets the worker run a few turns (the TS test's `tick`).
async fn tick() {
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
}

fn assert_spaced(calls: &[Call]) {
    for pair in calls.windows(2) {
        assert!(pair[1].at - pair[0].at >= GAP_MS, "{pair:?}");
    }
}

#[tokio::test]
async fn calls_go_one_at_a_time_a_second_apart() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let ids = join_all([
        outbox.send(1, "a", plain()),
        outbox.send(1, "b", plain()),
        outbox.send(2, "c", plain()),
    ])
    .await;
    assert_eq!(ids, [Some(100), Some(101), Some(102)]);
    assert_eq!(rig.texts(), ["a", "b", "c"]);
    assert_spaced(&rig.calls());
}

#[tokio::test]
async fn passes_the_keyboard_and_reply_target_on() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let go = keyboard("Go", "go");
    let opts = SendOpts {
        keyboard: Some(go.clone()),
        reply_to: Some(42),
    };
    outbox.send(1, "a", opts).await;
    let calls = rig.calls();
    assert_eq!(calls[0].keyboard, Some(go));
    assert_eq!(calls[0].reply_to, Some(42));
}

#[tokio::test]
async fn edits_within_5_s_coalesce_to_the_latest() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let first = outbox.send(1, "msg", plain()).await.unwrap();
    outbox.edit(1, first, "one", None, false).await;
    let sent_at = rig.calls()[1].at;
    let pending = [
        outbox.edit(1, first, "two", None, false),
        outbox.edit(1, first, "three", Some(keyboard("Stop", "stop")), false),
        outbox.edit(1, first, "four", Some(keyboard("Pause", "pause")), false),
    ];
    join_all(pending).await;
    assert_eq!(rig.texts(), ["msg", "one", "four"]);
    let calls = rig.calls();
    assert_eq!(calls[2].keyboard, Some(keyboard("Pause", "pause")));
    assert!(calls[2].at - sent_at >= EDIT_EVERY_MS);
}

#[tokio::test]
async fn a_held_edit_does_not_hold_up_other_messages() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let a = outbox.send(1, "a", plain()).await.unwrap();
    outbox.edit(1, a, "a1", None, false).await;
    let held = outbox.edit(1, a, "a2", None, false);
    let other = outbox.send(1, "b", plain()).await;
    assert_eq!(other, Some(101));
    held.await;
    assert_eq!(rig.texts(), ["a", "a1", "b", "a2"]);
}

#[tokio::test]
async fn a_final_edit_is_not_held_back() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "msg", plain()).await.unwrap();
    outbox.edit(1, id, "one", None, false).await;
    let sent_at = rig.calls()[1].at;
    outbox.edit(1, id, "done", None, true).await;
    assert_eq!(rig.texts(), ["msg", "one", "done"]);
    assert!(rig.calls()[2].at - sent_at < EDIT_EVERY_MS);
}

#[tokio::test]
async fn a_final_edit_replaces_a_held_one_and_a_later_send_waits_for_it() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "msg", plain()).await.unwrap();
    outbox.edit(1, id, "one", None, false).await;
    let held = outbox.edit(1, id, "two", None, false);
    let last = outbox.edit(1, id, "done", None, true);
    let summary = outbox.send(1, "summary", plain());
    tokio::join!(held, last, summary);
    assert_eq!(rig.texts(), ["msg", "one", "done", "summary"]);
}

#[tokio::test]
async fn an_unchanged_edit_is_skipped() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "msg", plain()).await.unwrap();
    outbox.edit(1, id, "one", None, false).await;
    outbox.edit(1, id, "one", None, true).await;
    outbox.edit(1, id, "msg", None, true).await;
    outbox.edit(1, id, "msg", None, true).await;
    assert_eq!(rig.texts(), ["msg", "one", "msg"]);
}

#[tokio::test]
async fn an_edit_that_only_changes_the_keyboard_is_sent() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "msg", plain()).await.unwrap();
    outbox
        .edit(1, id, "msg", Some(keyboard("Stop", "stop")), true)
        .await;
    assert_eq!(rig.calls().len(), 2);
}

#[tokio::test]
async fn an_empty_keyboard_is_not_the_same_as_none() {
    // TS compares JSON.stringify([text, keyboard]): `[]` and `null` differ
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "msg", plain()).await.unwrap();
    outbox.edit(1, id, "msg", Some(Vec::new()), true).await;
    outbox.edit(1, id, "msg", Some(Vec::new()), true).await;
    assert_eq!(rig.calls().len(), 2);
}

#[tokio::test]
async fn not_modified_counts_as_sent() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "msg", plain()).await.unwrap();
    rig.fail_next([fail(NotModified)]);
    outbox.edit(1, id, "one", None, true).await;
    outbox.edit(1, id, "one", None, true).await;
    assert_eq!(rig.texts(), ["msg"]);
    assert!(rig.logs().is_empty());
}

#[tokio::test]
async fn not_found_stops_edits_to_that_message() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let gone = outbox.send(1, "gone", plain()).await.unwrap();
    let other = outbox.send(1, "other", plain()).await.unwrap();
    rig.fail_next([fail(NotFound)]);
    outbox.edit(1, gone, "x", None, true).await;
    outbox.edit(1, gone, "y", None, true).await;
    outbox.edit(1, other, "z", None, true).await;
    assert_eq!(rig.texts(), ["gone", "other", "z"]);
}

#[tokio::test]
async fn outbox_survives_429_during_a_burst() {
    burst_with_429s(true).await;
}

#[tokio::test]
async fn the_edits_of_a_burst_coalesce() {
    let calls = burst_with_429s(false).await;
    // 40 edits asked for in one go: one call per message, with the last words
    let edits = calls.iter().filter(|c| c.method == "edit").count();
    assert_eq!(edits, 10, "{edits} edit calls");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outbox_survives_429_during_a_burst_on_several_threads() {
    burst_with_429s(true).await;
}

/// TS review focus: ten messages, three rounds of edits (the worker runs between them when `tick`), then a final edit
/// and a summary each, with every third call answered 429. The calls made.
async fn burst_with_429s(tick_between_rounds: bool) -> Vec<Call> {
    let rig = Rig::new();
    rig.rate_limit_every.store(3, Ordering::SeqCst);
    let outbox = rig.outbox();
    let ids: Vec<i64> = join_all((0..10).map(|i| outbox.send(1, format!("m{i}"), plain())))
        .await
        .into_iter()
        .map(Option::unwrap)
        .collect();
    assert_eq!(ids, (100..110).collect::<Vec<_>>());
    let mut edits = Vec::new();
    for round in 0..3 {
        for &id in &ids {
            edits.push(outbox.edit(1, id, format!("round {round} {id}"), None, false));
        }
        if tick_between_rounds {
            tick().await;
        }
    }
    let mut summaries = Vec::new();
    for &id in &ids {
        edits.push(outbox.edit(1, id, format!("done {id}"), None, true));
        summaries.push(outbox.send(
            1,
            format!("summary {id}"),
            SendOpts {
                keyboard: None,
                reply_to: Some(id),
            },
        ));
    }
    tokio::join!(join_all(edits), join_all(summaries));

    let calls = rig.calls();
    // nothing is sent twice (a 429 never reaches the record, so a repeat would show here)
    let keys: HashSet<String> = calls
        .iter()
        .map(|c| {
            format!(
                "{}|{:?}|{}|{:?}",
                c.method, c.message_id, c.text, c.reply_to
            )
        })
        .collect();
    assert_eq!(keys.len(), calls.len());
    for &id in &ids {
        let mine: Vec<&Call> = calls
            .iter()
            .filter(|c| c.method == "edit" && c.message_id == Some(id))
            .collect();
        assert_eq!(mine.last().unwrap().text, format!("done {id}"));
        let final_at = calls
            .iter()
            .position(|c| {
                c.method == "edit" && c.message_id == Some(id) && c.text == format!("done {id}")
            })
            .unwrap();
        let summary_at = calls
            .iter()
            .position(|c| c.method == "send" && c.text == format!("summary {id}"))
            .unwrap();
        assert!(summary_at > final_at);
        assert_eq!(calls[summary_at].reply_to, Some(id));
    }
    assert_eq!(calls.iter().filter(|c| c.method == "send").count(), 20);
    assert_spaced(&calls);
    assert!(rig.attempts.load(Ordering::SeqCst) > calls.len());
    assert!(rig.logs().is_empty(), "{:?}", rig.logs());
    calls
}

#[tokio::test]
async fn waits_retry_after_before_retrying_the_same_call() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([fail_with(RateLimited, Some(3), false)]);
    let start = rig.now();
    assert_eq!(outbox.send(1, "a", plain()).await, Some(100));
    let calls = rig.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].at - start >= 3000);
}

#[tokio::test]
async fn a_rate_limit_without_retry_after_waits_5_s() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([fail(RateLimited)]);
    let start = rig.now();
    assert_eq!(outbox.send(1, "a", plain()).await, Some(100));
    assert!(rig.calls()[0].at - start >= 5000);
}

#[tokio::test]
async fn network_errors_retry_three_times_and_then_give_up_with_none() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([
        fail_with(Network, None, true),
        fail(Server),
        fail_with(Network, None, true),
        fail_with(Network, None, true),
    ]);
    let start = rig.now();
    assert_eq!(outbox.send(1, "a", plain()).await, None);
    assert_eq!(rig.failures_left(), 0);
    assert!(rig.calls().is_empty());
    assert!(rig.now() - start >= 2000 + 4000 + 8000);
    assert_eq!(
        rig.logs(),
        ["sendMessage given up after 3 retries: network error"]
    );
    // the queue keeps working
    assert_eq!(outbox.send(1, "b", plain()).await, Some(100));
}

#[tokio::test]
async fn a_network_error_that_clears_up_within_the_retries_succeeds() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([fail_with(Network, None, true), fail(Server)]);
    assert_eq!(outbox.send(1, "a", plain()).await, Some(100));
    assert!(rig.logs().is_empty());
}

#[tokio::test]
async fn a_send_that_may_have_reached_telegram_is_not_repeated() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([fail(Network)]);
    assert_eq!(outbox.send(1, "a", plain()).await, None);
    assert!(rig.calls().is_empty());
    assert_eq!(rig.failures_left(), 0);
    assert_eq!(rig.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        rig.logs(),
        ["sendMessage not retried, it may have been delivered: network error"]
    );
    assert_eq!(outbox.send(1, "b", plain()).await, Some(100));
}

#[tokio::test]
async fn an_edit_retries_every_network_error() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "a", plain()).await.unwrap();
    rig.fail_next([fail(Network), fail(Network)]);
    outbox.edit(1, id, "x", None, true).await;
    assert_eq!(rig.texts(), ["a", "x"]);
    assert!(rig.logs().is_empty());
}

#[tokio::test]
async fn a_send_that_finds_no_chat_is_logged_and_gives_up() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([fail(NotFound)]);
    assert_eq!(outbox.send(1, "a", plain()).await, None);
    assert_eq!(
        rig.logs(),
        ["sendMessage failed (notFound): notFound error"]
    );
}

#[tokio::test]
async fn a_given_up_edit_is_logged_and_does_not_stop_the_queue() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let id = outbox.send(1, "a", plain()).await.unwrap();
    rig.fail_next([fail(Server), fail(Server), fail(Server), fail(Server)]);
    outbox.edit(1, id, "x", None, true).await;
    assert_eq!(
        rig.logs(),
        ["editMessageText given up after 3 retries: server error"]
    );
    outbox.edit(1, id, "y", None, true).await;
    assert_eq!(rig.texts(), ["a", "y"]);
}

#[tokio::test]
async fn unauthorized_gives_up_at_once() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    rig.fail_next([fail(Unauthorized)]);
    assert_eq!(outbox.send(1, "a", plain()).await, None);
    assert_eq!(
        rig.logs(),
        ["sendMessage failed (unauthorized): unauthorized error"]
    );
    assert!(rig.calls().is_empty());
}

#[tokio::test]
async fn drops_a_call_the_server_rejects_for_good() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    for kind in [BadRequest, TooLarge, Conflict] {
        rig.logs.lock().unwrap().clear();
        rig.fail_next([fail(kind)]);
        assert_eq!(outbox.send(1, "a", plain()).await, None);
        assert_eq!(rig.logs().len(), 1);
        assert_eq!(rig.failures_left(), 0);
    }
}

#[tokio::test]
async fn close_drops_the_queue() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let first = outbox.send(1, "a", plain());
    let second = outbox.send(1, "b", plain());
    let edit = outbox.edit(1, 5, "x", None, false);
    outbox.close();
    assert_eq!(first.await, None);
    assert_eq!(second.await, None);
    edit.await;
    assert!(rig.calls().is_empty());
    assert_eq!(outbox.send(1, "c", plain()).await, None);
    outbox.edit(1, 5, "y", None, true).await;
    assert!(rig.calls().is_empty());
}

#[tokio::test]
async fn close_resolves_a_call_that_is_waiting_to_retry_and_nothing_goes_out_afterwards() {
    let rig = Rig::new();
    let gate = CancellationToken::new();
    let api_calls = Arc::new(AtomicUsize::new(0));
    let waiting = Arc::new(AtomicUsize::new(0));
    let slow = Outbox::new(
        Arc::new(FnApi {
            send: Box::new({
                let api_calls = api_calls.clone();
                move |_, _| {
                    api_calls.fetch_add(1, Ordering::SeqCst);
                    Err(fail_with(RateLimited, Some(3), false))
                }
            }),
            edit: Box::new(|_, _, _| Ok(())),
        }),
        Arc::new(FnEnv {
            rig: rig.clone(),
            wait: Box::new({
                let gate = gate.clone();
                let waiting = waiting.clone();
                move |_| {
                    waiting.fetch_add(1, Ordering::SeqCst);
                    let gate = gate.clone();
                    Box::pin(async move {
                        gate.cancelled().await;
                        Ok(())
                    })
                }
            }),
            log: Box::new(|_| ()),
        }),
    );
    let sent = slow.send(1, "a", plain());
    // the call was rejected and is waiting to retry
    until(|| waiting.load(Ordering::SeqCst) > 0).await;
    assert_eq!(api_calls.load(Ordering::SeqCst), 1);
    slow.close();
    assert_eq!(sent.await, None);
    gate.cancel();
    // the worker wakes from its wait, sees the outbox closed and ends: it waits for nothing more
    until(|| !slow.is_working()).await;
    assert_eq!(api_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_call_queued_while_the_worker_idles_goes_out_at_once() {
    let rig = Rig::new();
    let gate = CancellationToken::new();
    let idle_waits = Arc::new(Mutex::new(Vec::<u64>::new()));
    let idle = Outbox::new(
        Arc::new(FnApi {
            send: Box::new({
                let rig = rig.clone();
                move |_, text| {
                    rig.record(Call {
                        at: rig.now(),
                        method: "send",
                        chat_id: 1,
                        message_id: None,
                        text: text.to_string(),
                        keyboard: None,
                        reply_to: None,
                    });
                    Ok(rig.next_id.fetch_add(1, Ordering::SeqCst))
                }
            }),
            edit: Box::new({
                let rig = rig.clone();
                move |_, id, text| {
                    rig.record(Call {
                        at: rig.now(),
                        method: "edit",
                        chat_id: 1,
                        message_id: Some(id),
                        text: text.to_string(),
                        keyboard: None,
                        reply_to: None,
                    });
                    Ok(())
                }
            }),
        }),
        Arc::new(FnEnv {
            rig: rig.clone(),
            wait: Box::new({
                let rig = rig.clone();
                let gate = gate.clone();
                let idle_waits = idle_waits.clone();
                move |ms| {
                    if ms as i64 <= GAP_MS {
                        rig.clock.fetch_add(ms as i64, Ordering::SeqCst);
                        return Box::pin(async { Ok(()) });
                    }
                    idle_waits.lock().unwrap().push(ms);
                    // the idle timeout: it never ends by itself
                    let gate = gate.clone();
                    Box::pin(async move {
                        gate.cancelled().await;
                        Ok(())
                    })
                }
            }),
            log: Box::new(|_| ()),
        }),
    );
    let id = idle.send(1, "a", plain()).await.unwrap();
    idle.edit(1, id, "one", None, false).await;
    let held = idle.edit(1, id, "two", None, false);
    until(|| !idle_waits.lock().unwrap().is_empty()).await;
    tick().await;
    assert_eq!(idle_waits.lock().unwrap().len(), 1);
    assert_eq!(rig.texts(), ["a", "one"]);
    assert_eq!(idle.send(1, "b", plain()).await, Some(id + 1));
    assert_eq!(rig.texts(), ["a", "one", "b"]);
    idle.close();
    gate.cancel();
    held.await;
}

#[tokio::test]
async fn a_logger_or_a_wait_that_breaks_does_not_stop_the_queue() {
    let rig = Rig::new();
    // a logger that panics (the TS logger throws)
    let flaky = Outbox::new(
        Arc::new(FnApi {
            send: Box::new({
                let rig = rig.clone();
                move |_, text| {
                    if text == "bad" {
                        return Err(fail(BadRequest));
                    }
                    Ok(rig.next_id.fetch_add(1, Ordering::SeqCst))
                }
            }),
            edit: Box::new(|_, _, _| Ok(())),
        }),
        Arc::new(FnEnv {
            rig: rig.clone(),
            wait: Box::new({
                let rig = rig.clone();
                move |ms| {
                    rig.clock.fetch_add(ms as i64, Ordering::SeqCst);
                    Box::pin(async { Ok(()) })
                }
            }),
            log: Box::new(|_| panic!("log broke")),
        }),
    );
    // the log call breaks
    assert_eq!(flaky.send(1, "bad", plain()).await, None);
    assert_eq!(flaky.send(1, "ok", plain()).await, Some(100));

    let wait_breaks = Arc::new(Mutex::new(true));
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let waity = Outbox::new(
        Arc::new(FnApi {
            send: Box::new({
                let rig = rig.clone();
                move |_, _| Ok(rig.next_id.fetch_add(1, Ordering::SeqCst))
            }),
            edit: Box::new(|_, _, _| Ok(())),
        }),
        Arc::new(FnEnv {
            rig: rig.clone(),
            wait: Box::new({
                let rig = rig.clone();
                let wait_breaks = wait_breaks.clone();
                move |ms| {
                    let mut breaks = wait_breaks.lock().unwrap();
                    if *breaks && ms > 0 {
                        *breaks = false;
                        return Box::pin(async { Err("wait broke".to_string()) });
                    }
                    rig.clock.fetch_add(ms as i64, Ordering::SeqCst);
                    Box::pin(async { Ok(()) })
                }
            }),
            log: Box::new({
                let logs = logs.clone();
                move |text| logs.lock().unwrap().push(text.to_string())
            }),
        }),
    );
    let first = waity.send(1, "a", plain());
    let second = waity.send(1, "b", plain());
    let third = waity.send(1, "c", plain());
    assert!(first.await.is_some());
    // the wait before it broke
    assert_eq!(second.await, None);
    assert!(third.await.is_some());
    assert_eq!(*logs.lock().unwrap(), ["outbox error: wait broke"]);
}

#[tokio::test]
async fn remembers_at_most_500_messages() {
    let rig = Rig::new();
    let outbox = rig.outbox();
    let ids = join_all((0..600).map(|i| outbox.send(1, format!("m{i}"), plain()))).await;
    // 600 messages edited: each edit is stored with its time
    join_all(
        ids.iter()
            .map(|id| outbox.edit(1, id.unwrap(), "edited", None, true)),
    )
    .await;
    // and 600 messages found gone
    rig.fail_next((0..600).map(|_| fail(NotFound)));
    join_all((0..600).map(|i| outbox.edit(1, 10_000 + i, "gone", None, true))).await;
    assert_eq!(rig.failures_left(), 0);
    let remembered = outbox.remembered();
    assert_eq!(remembered.last_sent, 500);
    assert_eq!(remembered.last_edit_at, 500);
    assert_eq!(remembered.gone, 500);
}

#[tokio::test]
async fn the_least_recently_stored_message_is_forgotten_first() {
    // message 100's state is stored first: after 500 newer ones it is forgotten, so an unchanged edit goes out again
    let rig = Rig::new();
    let outbox = rig.outbox();
    let ids = join_all((0..501).map(|i| outbox.send(1, format!("m{i}"), plain()))).await;
    let (oldest, newest) = (ids[0].unwrap(), ids[500].unwrap());
    outbox.edit(1, newest, "m500", None, true).await;
    outbox.edit(1, oldest, "m0", None, true).await;
    let calls = rig.calls();
    assert_eq!(calls.len(), 502);
    assert_eq!(calls[501].message_id, Some(oldest));
}

#[tokio::test]
async fn an_api_call_that_panics_ends_only_that_call() {
    let rig = Rig::new();
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let outbox = Outbox::new(
        Arc::new(FnApi {
            send: Box::new({
                let rig = rig.clone();
                move |_, text| {
                    if text == "boom" {
                        panic!("the api broke");
                    }
                    Ok(rig.next_id.fetch_add(1, Ordering::SeqCst))
                }
            }),
            edit: Box::new(|_, _, _| panic!("the edit broke")),
        }),
        Arc::new(FnEnv {
            rig: rig.clone(),
            wait: Box::new({
                let rig = rig.clone();
                move |ms| {
                    rig.clock.fetch_add(ms as i64, Ordering::SeqCst);
                    Box::pin(async { Ok(()) })
                }
            }),
            log: Box::new({
                let logs = logs.clone();
                move |text| logs.lock().unwrap().push(text.to_string())
            }),
        }),
    );
    let boom = outbox.send(1, "boom", plain());
    let after = outbox.send(1, "after", plain());
    assert_eq!(settled(boom).await, None);
    assert_eq!(settled(after).await, Some(100));
    // an edit that panics ends too, and the queue goes on
    settled(outbox.edit(1, 100, "x", None, true)).await;
    assert_eq!(settled(outbox.send(1, "later", plain())).await, Some(101));
    assert_eq!(
        *logs.lock().unwrap(),
        [
            "outbox error: the api broke",
            "outbox error: the edit broke"
        ]
    );
}

#[tokio::test]
async fn a_call_made_off_the_runtime_still_goes_out() {
    let rig = Rig::new();
    let outbox = Arc::new(rig.outbox());
    // a thread of the app's own, outside any runtime, queues a message
    let sent = std::thread::spawn({
        let outbox = outbox.clone();
        move || -> BoxFuture<'static, Option<i64>> {
            Box::pin(outbox.send(1, "from a thread", plain()))
        }
    })
    .join()
    .expect("queueing never panics");
    assert_eq!(settled(sent).await, Some(100));
    assert_eq!(rig.texts(), ["from a thread"]);
}

/// The call's end, which must come within a few seconds (a wedged outbox would never give it).
async fn settled<T>(call: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(5), call)
        .await
        .expect("the call never settled")
}

#[test]
fn a_worker_whose_runtime_goes_away_unpolled_leaves_the_outbox_idle() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rig = Rig::new();
    let outbox = runtime.block_on(async { rig.outbox() });
    // queued from outside the runtime: its worker is spawned there but never polled
    drop(outbox.send(1, "never", plain()));
    assert!(outbox.is_working());
    drop(runtime);
    assert!(!outbox.is_working());
}
