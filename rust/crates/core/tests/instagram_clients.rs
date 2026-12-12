//! The network clients (TS `fetch-media.test.ts`, `saved-client.test.ts`), against the test server.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::instagram::fetch_media::fetch_media;
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedSource};
use turbodl_core::instagram::saved_client::{EngineGet, HttpAnswer, HttpGet, SavedClient};
use turbodl_core::model::BrowserCookie;
use turbodl_testkit::{FileSpec, TestServer};

fn headers() -> Headers {
    HashMap::from([
        (
            "Referer".to_string(),
            "https://www.instagram.com/".to_string(),
        ),
        ("User-Agent".to_string(), "Agent/1".to_string()),
    ])
}

fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

// fetch_media

#[tokio::test]
async fn writes_the_whole_file_under_its_name_and_leaves_no_temporary_file() {
    let server = TestServer::start().await;
    let data = bytes(200_000);
    server.set_file(
        "/a.jpg",
        FileSpec {
            content_type: Some("image/jpeg".into()),
            ..FileSpec::new(data.clone())
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("11.jpg");
    let seen = Mutex::new(Vec::<f64>::new());
    let progress = |f: f64| seen.lock().unwrap().push(f);
    fetch_media(
        &HttpClient::new(),
        &server.url("/a.jpg"),
        &file,
        &headers(),
        Some(&progress),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), data);
    assert_eq!(names(dir.path()), vec!["11.jpg"]);
    assert_eq!(seen.lock().unwrap().last(), Some(&1.0));
    server.close().await;
}

#[tokio::test]
async fn leaves_nothing_behind_when_the_server_fails_or_drops_the_connection() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = HttpClient::new();
    let cancel = CancellationToken::new();
    server.set_file(
        "/broken.jpg",
        FileSpec {
            status: Some(500),
            ..FileSpec::new(vec![0u8; 10])
        },
    );
    let err = fetch_media(
        &client,
        &server.url("/broken.jpg"),
        &dir.path().join("1.jpg"),
        &headers(),
        None,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, EngineError::Http(500)), "{err:?}");
    server.set_file(
        "/dropped.mp4",
        FileSpec {
            drop_after: Some(1000),
            drop_count: 5,
            ..FileSpec::new(bytes(100_000))
        },
    );
    assert!(
        fetch_media(
            &client,
            &server.url("/dropped.mp4"),
            &dir.path().join("2.mp4"),
            &headers(),
            None,
            &cancel,
        )
        .await
        .is_err()
    );
    assert_eq!(names(dir.path()), Vec::<String>::new());
    server.close().await;
}

#[tokio::test]
async fn leaves_nothing_behind_when_it_is_called_off() {
    let server = TestServer::start().await;
    server.set_file(
        "/slow.mp4",
        FileSpec {
            throttle_bytes_per_sec: Some(100_000),
            ..FileSpec::new(bytes(500_000))
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    });
    let err = fetch_media(
        &HttpClient::new(),
        &server.url("/slow.mp4"),
        &dir.path().join("3.mp4"),
        &headers(),
        None,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, EngineError::Aborted), "{err:?}");
    assert!(!dir.path().join("3.mp4").exists());
    assert_eq!(names(dir.path()), Vec::<String>::new());
    server.close().await;
}

#[tokio::test]
async fn sends_what_a_browser_sends_for_a_picture_and_no_cookies() {
    let server = TestServer::start().await;
    server.set_file("/b.jpg", FileSpec::new(b"x".to_vec()));
    let dir = tempfile::tempdir().unwrap();
    fetch_media(
        &HttpClient::new(),
        &server.url("/b.jpg"),
        &dir.path().join("b.jpg"),
        &headers(),
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let sent = &server.requests()[0];
    assert_eq!(
        [
            sent.header("referer"),
            sent.header("user-agent"),
            sent.header("cookie")
        ],
        [Some("https://www.instagram.com/"), Some("Agent/1"), None]
    );
    server.close().await;
}

#[tokio::test]
async fn refuses_a_file_that_ends_short_of_its_length_and_keeps_an_old_copy_untouched() {
    // a chunked answer has no length to check; a dropped one with a length is refused
    let server = TestServer::start().await;
    server.set_file(
        "/short.jpg",
        FileSpec {
            drop_after: Some(500),
            drop_count: 5,
            ..FileSpec::new(bytes(5_000))
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("old.jpg");
    std::fs::write(&file, b"old").unwrap();
    assert!(
        fetch_media(
            &HttpClient::new(),
            &server.url("/short.jpg"),
            &file,
            &headers(),
            None,
            &CancellationToken::new(),
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"old");
    assert_eq!(names(dir.path()), vec!["old.jpg"]);
    server.close().await;
}

// SavedClient

fn cookie(name: &str, value: &str, expires: f64) -> BrowserCookie {
    BrowserCookie {
        domain: ".instagram.com".into(),
        host_only: false,
        path: "/".into(),
        secure: true,
        expires,
        name: name.into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }
}

fn jar() -> Vec<BrowserCookie> {
    vec![
        cookie("csrftoken", "tok", 0.0),
        cookie("sessionid", "s", 0.0),
        cookie("old", "x", 1000.0),
    ]
}

type Calls = Arc<Mutex<Vec<(String, Headers)>>>;

struct Fake {
    calls: Calls,
    answer: HttpAnswer,
}

#[async_trait]
impl HttpGet for Fake {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.calls
            .lock()
            .unwrap()
            .push((url.to_string(), headers.clone()));
        Ok(self.answer.clone())
    }
}

fn fake_get(status: u16, body: &str) -> (Box<dyn HttpGet>, Calls) {
    let calls: Calls = Arc::default();
    let get = Fake {
        calls: calls.clone(),
        answer: HttpAnswer {
            status,
            body: body.to_string(),
        },
    };
    (Box::new(get), calls)
}

const LAST_PAGE: &str = r#"{"items":[],"more_available":false,"status":"ok"}"#;

fn kind_of(err: Box<dyn Error + Send + Sync>) -> Option<SavedErrorKind> {
    err.downcast_ref::<SavedError>().map(|e| e.kind)
}

fn no_stop() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn asks_all_and_a_collection_at_their_feed_addresses() {
    let (get, calls) = fake_get(200, LAST_PAGE);
    let client = SavedClient::new(jar, "Agent/1", get);
    client
        .page(&SavedSource::All, None, &no_stop())
        .await
        .unwrap();
    client
        .page(
            &SavedSource::Collection { id: "102".into() },
            None,
            &no_stop(),
        )
        .await
        .unwrap();
    let urls: Vec<String> = calls.lock().unwrap().iter().map(|c| c.0.clone()).collect();
    assert_eq!(
        urls,
        [
            "https://www.instagram.com/api/v1/feed/saved/posts/",
            "https://www.instagram.com/api/v1/feed/collection/102/posts/"
        ]
    );
}

#[tokio::test]
async fn percent_encodes_everything_but_letters_and_digits_in_the_cursor() {
    let (get, calls) = fake_get(200, LAST_PAGE);
    SavedClient::new(jar, "Agent/1", get)
        .page(&SavedSource::All, Some("a b/c=d-e_f.g"), &no_stop())
        .await
        .unwrap();
    assert_eq!(
        calls.lock().unwrap()[0].0,
        "https://www.instagram.com/api/v1/feed/saved/posts/?max_id=a%20b%2Fc%3Dd%2De%5Ff%2Eg"
    );
}

#[tokio::test]
async fn sends_exactly_the_web_clients_headers_with_the_unexpired_cookies() {
    let (get, calls) = fake_get(200, LAST_PAGE);
    SavedClient::new(jar, "Agent/1", get)
        .page(&SavedSource::All, None, &no_stop())
        .await
        .unwrap();
    let expected: Headers = [
        ("Cookie", "csrftoken=tok; sessionid=s"),
        ("X-IG-App-ID", "936619743392459"),
        ("X-CSRFToken", "tok"),
        ("X-Requested-With", "XMLHttpRequest"),
        ("Referer", "https://www.instagram.com/"),
        ("User-Agent", "Agent/1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(calls.lock().unwrap()[0].1, expected);
}

/// The agent the browser has, asked when the first request goes out, then kept.
#[tokio::test]
async fn sends_the_browsers_agent_asked_for_once() {
    use futures_util::FutureExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use turbodl_core::instagram::agent::Agent;
    let asked = Arc::new(AtomicUsize::new(0));
    let agent = Agent::resolved_by(Arc::new({
        let asked = asked.clone();
        move || {
            asked.fetch_add(1, Ordering::SeqCst);
            async { Ok("Browser/9".to_string()) }.boxed()
        }
    }));
    let (get, calls) = fake_get(200, LAST_PAGE);
    let client = SavedClient::new(jar, agent, get);
    for _ in 0..2 {
        client
            .page(&SavedSource::All, None, &no_stop())
            .await
            .unwrap();
    }
    let agents: Vec<String> = calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.1["User-Agent"].clone())
        .collect();
    assert_eq!(agents, ["Browser/9", "Browser/9"]);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

/// No browser to tell its agent: nothing is sent with the session, and the reason is the error.
#[tokio::test]
async fn sends_nothing_when_the_browsers_agent_cant_be_had() {
    use futures_util::FutureExt;
    use turbodl_core::instagram::agent::Agent;
    let agent = Agent::resolved_by(Arc::new(|| async { Err("no browser".to_string()) }.boxed()));
    let (get, calls) = fake_get(200, LAST_PAGE);
    let client = SavedClient::new(jar, agent, get);
    let err = client
        .page(&SavedSource::All, None, &no_stop())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "no browser");
    assert!(client.username(&no_stop()).await.is_err());
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn asks_nothing_without_a_live_session() {
    let (get, calls) = fake_get(200, LAST_PAGE);
    let client = SavedClient::new(|| vec![cookie("csrftoken", "tok", 0.0)], "Agent/1", get);
    let err = client
        .page(&SavedSource::All, None, &no_stop())
        .await
        .unwrap_err();
    assert_eq!(kind_of(err), Some(SavedErrorKind::SignedOut));
    let (get, _) = fake_get(200, LAST_PAGE);
    let expired = SavedClient::new(|| vec![cookie("sessionid", "s", 1000.0)], "Agent/1", get);
    let err = expired.username(&no_stop()).await.unwrap_err();
    assert_eq!(kind_of(err), Some(SavedErrorKind::SignedOut));
    let (get, _) = fake_get(200, LAST_PAGE);
    let empty = SavedClient::new(|| vec![cookie("sessionid", "", 0.0)], "Agent/1", get);
    assert!(empty.username(&no_stop()).await.is_err());
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reads_the_username_from_the_edit_profile_form() {
    let (get, calls) = fake_get(
        200,
        r#"{"form_data":{"username":"sample.user"},"status":"ok"}"#,
    );
    let name = SavedClient::new(jar, "Agent/1", get)
        .username(&no_stop())
        .await
        .unwrap();
    assert_eq!(name, "sample.user");
    assert_eq!(
        calls.lock().unwrap()[0].0,
        "https://www.instagram.com/api/v1/accounts/edit/web_form_data/"
    );
}

#[tokio::test]
async fn passes_instagrams_push_back_on() {
    let (get, _) = fake_get(429, "");
    let err = SavedClient::new(jar, "Agent/1", get)
        .page(&SavedSource::All, None, &no_stop())
        .await
        .unwrap_err();
    assert_eq!(kind_of(err), Some(SavedErrorKind::RateLimited));
}

// EngineGet

#[tokio::test]
async fn answers_the_status_and_the_body_with_the_headers_it_was_given() {
    let server = TestServer::start().await;
    server.set_file(
        "/api",
        FileSpec {
            content_type: Some("application/json".into()),
            ..FileSpec::new(br#"{"status":"ok"}"#.to_vec())
        },
    );
    let get = EngineGet(HttpClient::new());
    let one: Headers = HashMap::from([("X-IG-App-ID".to_string(), "1".to_string())]);
    let answer = get
        .get(&server.url("/api"), &one, &no_stop())
        .await
        .unwrap();
    assert_eq!(
        answer,
        HttpAnswer {
            status: 200,
            body: r#"{"status":"ok"}"#.to_string()
        }
    );
    assert_eq!(server.requests()[0].header("x-ig-app-id"), Some("1"));
    let missing = get
        .get(&server.url("/missing"), &Headers::new(), &no_stop())
        .await
        .unwrap();
    assert_eq!(missing.status, 404);
    server.close().await;
}

#[tokio::test]
async fn refuses_an_answer_past_sixteen_megabytes() {
    let server = TestServer::start().await;
    server.set_file("/big", FileSpec::new(vec![b'a'; 16 * 1024 * 1024 + 1]));
    server.set_file("/edge", FileSpec::new(vec![b'a'; 16 * 1024 * 1024]));
    let get = EngineGet(HttpClient::new());
    let err = get
        .get(&server.url("/big"), &Headers::new(), &no_stop())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Instagram's answer is too large.");
    let edge = get
        .get(&server.url("/edge"), &Headers::new(), &no_stop())
        .await
        .unwrap();
    assert_eq!(edge.body.len(), 16 * 1024 * 1024);
    server.close().await;
}
