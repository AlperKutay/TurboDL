//! The jobs API's client (port of `apps/desktop/test/cli/client.test.ts`), against the real routes (core's bridge)
//! backed by the stand-in app.
//!
//! Adapted from the TS: the TS fake set a cancelled job's state itself; this one notes the cancel, so "creates,
//! lists, reads and cancels jobs" checks what the app was asked.

mod common;

use std::io::Write;
use std::net::TcpListener;
use std::time::Duration;

use common::{FakeApi, TOKEN, make_job};
use serde_json::{Value, json};
use turbodl_cli::client::{ApiClient, ApiError, LOST, ping};
use turbodl_cli::discover::Connection;
use turbodl_core::api::{ApiInfo, InstagramLoginResult};
use turbodl_core::jobs::model::{JobEventBody, JobRequest, JobState};

fn conn(port: u16, token: &str) -> Connection {
    Connection {
        port,
        token: token.into(),
    }
}

fn client(fake: &FakeApi) -> ApiClient {
    ApiClient::new(conn(fake.port(), TOKEN))
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn reads_info_and_pings() {
    let fake = FakeApi::start().await;
    assert_eq!(
        client(&fake).info().await.unwrap(),
        ApiInfo {
            app: "turbodl".into(),
            version: "1.2.3".into(),
            api: 1,
            instagram: InstagramLoginResult {
                signed_in: false,
                username: None
            },
            features: vec!["posts".into()],
        }
    );
    assert!(ping(&conn(fake.port(), TOKEN)).await);
    assert!(!ping(&conn(fake.port(), "wrong")).await);
}

#[tokio::test]
async fn creates_lists_reads_and_cancels_jobs() {
    let fake = FakeApi::start().await;
    let c = client(&fake);
    let job = c
        .create_job(&JobRequest::url("https://example.com/a.zip"))
        .await
        .unwrap();
    assert_eq!(job.value.id, "job1");
    let ids: Vec<String> = c.jobs().await.unwrap().into_iter().map(|j| j.id).collect();
    assert_eq!(ids, ["job1"]);
    assert_eq!(c.job("job1").await.unwrap().unwrap().value.id, "job1");
    assert_eq!(c.cancel("job1").await.unwrap().unwrap().value.id, "job1");
    assert_eq!(fake.state().cancelled, ["job1"]);
}

#[tokio::test]
async fn turns_a_400_into_an_api_error_with_the_apis_message() {
    let fake = FakeApi::start().await;
    let err = client(&fake)
        .create_job(&JobRequest::url("ftp://nope"))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ApiError {
            status: 400,
            message: "url".into()
        }
    );
}

#[tokio::test]
async fn returns_none_for_an_unknown_job() {
    let fake = FakeApi::start().await;
    let c = client(&fake);
    assert!(c.job("nope").await.unwrap().is_none());
    assert!(c.cancel("nope").await.unwrap().is_none());
}

#[tokio::test]
async fn sends_a_job_id_as_encode_uri_component_does() {
    let fake = FakeApi::start().await;
    let id = "a b/c?d#é";
    fake.state().set_job(make_job(id));
    let c = client(&fake);
    assert_eq!(c.job(id).await.unwrap().unwrap().value.id, id);
    assert_eq!(c.cancel(id).await.unwrap().unwrap().value.id, id);
}

#[tokio::test]
async fn handles_instagram_login_and_logout() {
    let fake = FakeApi::start().await;
    fake.state().instagram = InstagramLoginResult {
        signed_in: true,
        username: Some("someone".into()),
    };
    let c = client(&fake);
    assert_eq!(
        c.instagram_login().await.unwrap(),
        InstagramLoginResult {
            signed_in: true,
            username: Some("someone".into())
        }
    );
    c.instagram_logout().await.unwrap();
    assert!(fake.state().logged_out);
}

#[tokio::test]
async fn yields_events_from_job_to_end_then_stops() {
    let fake = FakeApi::start().await;
    fake.state().set_job(make_job("j"));
    let mut events = client(&fake).events("j").await.unwrap();
    fake.subscribed("j", 1).await;
    fake.push(
        "j",
        JobEventBody::State {
            state: JobState::Running,
        },
    );
    fake.end("j", |j| j.state = JobState::Done);
    let mut types = vec![];
    while let Some(line) = events.next().await.unwrap() {
        let v: Value = serde_json::from_str(&line.text).unwrap();
        types.push(v["type"].as_str().unwrap().to_string());
    }
    assert_eq!(types, ["job", "state", "end"]);
}

#[tokio::test]
async fn stops_when_the_server_closes_the_stream_without_end() {
    let fake = FakeApi::start().await;
    fake.state().set_job(make_job("j"));
    let mut events = client(&fake).events("j").await.unwrap();
    fake.subscribed("j", 1).await;
    let first = events.next().await.unwrap().unwrap();
    assert!(first.text.starts_with(r#"{"type":"job""#));
    fake.stop().await;
    assert!(events.next().await.unwrap().is_none());
}

#[tokio::test]
async fn lets_go_of_the_stream_when_dropped() {
    let fake = FakeApi::start().await;
    fake.state().set_job(make_job("j"));
    let mut events = client(&fake).events("j").await.unwrap();
    fake.subscribed("j", 1).await;
    assert!(events.next().await.unwrap().is_some());
    assert_eq!(fake.listeners("j"), 1);
    drop(events);
    fake.until(|s| s.listeners("j") == 0).await;
}

#[tokio::test]
async fn reports_a_wrong_token_as_403() {
    let fake = FakeApi::start().await;
    let bad = ApiClient::new(conn(fake.port(), "wrong"));
    assert_eq!(
        bad.info().await.unwrap_err(),
        ApiError {
            status: 403,
            message: "TurboDL refused the key in api.json.".into()
        }
    );
}

#[tokio::test]
async fn reports_a_closed_port_as_a_lost_connection() {
    let port = closed_port();
    // not the stand-in app's key: should another test's app take the port meanwhile, this fails loudly instead of
    // passing
    let err = ApiClient::new(conn(port, "no-app-has-this-key"))
        .info()
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ApiError {
            status: 0,
            message: "Lost the connection to TurboDL.".into()
        }
    );
    assert_eq!(LOST, "Lost the connection to TurboDL.");
    assert!(!ping(&conn(port, "no-app-has-this-key")).await);
}

#[tokio::test]
async fn gives_up_a_ping_that_gets_no_answer_after_2_seconds() {
    // a stale api.json may name a port another program holds, which takes the connection and says nothing
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let held = std::thread::spawn(move || {
        let (socket, _) = silent.accept().unwrap();
        std::thread::sleep(Duration::from_secs(5));
        drop(socket);
    });
    let started = std::time::Instant::now();
    let answered = tokio::time::timeout(Duration::from_secs(4), ping(&conn(port, TOKEN))).await;
    let took = started.elapsed();
    assert_eq!(answered, Ok(false), "no answer within 4 s");
    assert!(took >= Duration::from_millis(1900), "{took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    drop(held);
}

#[tokio::test]
async fn rejects_events_for_an_unknown_job_and_for_a_wrong_token() {
    let fake = FakeApi::start().await;
    fake.state().set_job(make_job("j"));
    assert_eq!(
        client(&fake).events("nope").await.err(),
        Some(ApiError {
            status: 404,
            message: "not found".into()
        })
    );
    let bad = ApiClient::new(conn(fake.port(), "wrong"));
    assert_eq!(
        bad.events("j").await.err(),
        Some(ApiError {
            status: 403,
            message: "TurboDL refused the key in api.json.".into()
        })
    );
}

/// Serves one answer from a raw socket: `head`, then the body in `parts`, 30 ms apart, then closes.
fn raw_server(parts: Vec<Vec<u8>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = [0u8; 4096];
        let _ = std::io::Read::read(&mut socket, &mut request);
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n";
        socket.write_all(head.as_bytes()).unwrap();
        for part in parts {
            socket.write_all(&part).unwrap();
            socket.flush().unwrap();
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    port
}

#[tokio::test]
async fn reassembles_a_line_and_a_multi_byte_character_split_across_chunks() {
    let warning = json!({"type": "warning", "message": "café 日本", "jobId": "j"});
    let state = json!({"type": "state", "state": "done", "jobId": "j"});
    let bytes = format!("{warning}\n{state}\n").into_bytes();
    // cut inside the two-byte "é"
    let at = bytes.windows(2).position(|w| w == "é".as_bytes()).unwrap() + 1;
    let port = raw_server(vec![bytes[..at].to_vec(), bytes[at..].to_vec()]);
    let mut events = ApiClient::new(conn(port, TOKEN)).events("j").await.unwrap();
    let mut got: Vec<Value> = vec![];
    while let Some(line) = events.next().await.unwrap() {
        got.push(serde_json::from_str(&line.text).unwrap());
        assert!(line.event.is_some());
    }
    assert_eq!(got, [warning, state]);
}

#[tokio::test]
async fn drops_a_last_line_the_stream_cut_and_refuses_a_line_that_isnt_json() {
    let port = raw_server(vec![
        b"{\"type\":\"state\",\"state\":\"done\",\"jobId\":\"j\"}\n{\"type\":\"sta".to_vec(),
    ]);
    let mut events = ApiClient::new(conn(port, TOKEN)).events("j").await.unwrap();
    assert!(events.next().await.unwrap().is_some());
    assert!(events.next().await.unwrap().is_none());

    let port = raw_server(vec![b"\n  \n{nope}\n".to_vec()]);
    let mut events = ApiClient::new(conn(port, TOKEN)).events("j").await.unwrap();
    assert!(events.next().await.is_err());
}

#[tokio::test]
async fn reads_the_profile_list_routes() {
    let fake = FakeApi::start().await;
    let c = client(&fake);
    assert!(c.current_list().await.unwrap().is_none());
    assert!(c.stop_list().await.unwrap().is_none());
    let started = c
        .start_list(&turbodl_core::api::ListRequest {
            profiles: vec!["nasa".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(started.value.name, "API list");
    assert_eq!(fake.state().list_requests[0].usernames, ["nasa"]);
    fake.state().list_refusal = Some("Close the list that is there first.".into());
    assert_eq!(
        c.start_list(&turbodl_core::api::ListRequest {
            profiles: vec!["nasa".into()],
            ..Default::default()
        })
        .await
        .unwrap_err(),
        ApiError {
            status: 409,
            message: "Close the list that is there first.".into()
        }
    );
    let stopped = c.stop_list().await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(stopped.value.state).unwrap(),
        "stopped"
    );
}

#[test]
fn says_another_status_without_an_error_text() {
    assert_eq!(
        ApiError::from_answer(500, &json!({"nope": 1})),
        ApiError {
            status: 500,
            message: "TurboDL answered 500.".into()
        }
    );
    assert_eq!(
        ApiError::from_answer(500, &json!({"error": "broke"})).message,
        "broke"
    );
    assert_eq!(
        ApiError::from_answer(403, &json!({"error": "forbidden"})).message,
        "TurboDL refused the key in api.json."
    );
}

/// Node's `http.request` follows no redirect: a 3xx is the app's answer ("TurboDL answered 302."), never a second
/// request (a program on a stale port must not steer the command, token and all, anywhere else).
#[tokio::test]
async fn follows_no_redirect() {
    use std::io::{BufRead, BufReader};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { break };
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                line.clear();
            }
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let answer = if n == 0 {
                "HTTP/1.1 302 Found\r\nLocation: /v1/info\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            } else {
                let body = r#"{"app":"turbodl","version":"1","api":1,"instagram":{"signedIn":false},"features":[]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = socket.write_all(answer.as_bytes());
        }
    });
    let err = ApiClient::new(conn(port, TOKEN)).info().await.unwrap_err();
    assert_eq!(
        err,
        ApiError {
            status: 302,
            message: "TurboDL answered 302.".into()
        }
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}
