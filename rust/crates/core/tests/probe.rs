use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{DEFAULT_USER_AGENT, EngineError, HttpClient};
use turbodl_core::engine::probe::probe;
use turbodl_testkit::{FileSpec, TestServer};

const TIMEOUT: Duration = Duration::from_secs(20);

fn none() -> HashMap<String, String> {
    HashMap::new()
}

fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn probe_url(
    server: &TestServer,
    path: &str,
) -> Result<turbodl_core::engine::probe::ProbeResult, EngineError> {
    probe(&HttpClient::new(), &server.url(path), &none(), TIMEOUT).await
}

#[tokio::test]
async fn detects_size_and_range_support() {
    let server = TestServer::start().await;
    server.set_file(
        "/files/a.bin",
        FileSpec {
            etag: Some("\"v1\"".into()),
            content_type: Some("application/zip".into()),
            ..FileSpec::new(vec![1u8; 5000])
        },
    );
    let info = probe_url(&server, "/files/a.bin").await.unwrap();
    assert_eq!(info.size, Some(5000));
    assert!(info.resumable);
    assert_eq!(info.filename.as_deref(), Some("a.bin"));
    assert_eq!(info.mime.as_deref(), Some("application/zip"));
    assert_eq!(info.etag.as_deref(), Some("\"v1\""));
    assert_eq!(server.requests()[0].range.as_deref(), Some("bytes=0-0"));
}

#[tokio::test]
async fn handles_servers_without_range_support() {
    let server = TestServer::start().await;
    server.set_file(
        "/nr.bin",
        FileSpec {
            ranges: false,
            ..FileSpec::new(vec![0u8; 3000])
        },
    );
    let info = probe_url(&server, "/nr.bin").await.unwrap();
    assert!(!info.resumable);
    assert_eq!(info.size, Some(3000));
}

#[tokio::test]
async fn reports_an_unknown_size_for_chunked_responses() {
    let server = TestServer::start().await;
    server.set_file(
        "/chunked",
        FileSpec {
            ranges: false,
            omit_length: true,
            ..FileSpec::new(vec![0u8; 3000])
        },
    );
    let info = probe_url(&server, "/chunked").await.unwrap();
    assert_eq!(info.size, None);
    assert!(!info.resumable);
}

#[tokio::test]
async fn uses_content_disposition_for_the_name() {
    let server = TestServer::start().await;
    server.set_file(
        "/get",
        FileSpec {
            content_disposition: Some("attachment; filename*=UTF-8''r%C3%A9sum%C3%A9.zip".into()),
            ..FileSpec::new(vec![0u8; 10])
        },
    );
    assert_eq!(
        probe_url(&server, "/get")
            .await
            .unwrap()
            .filename
            .as_deref(),
        Some("résumé.zip")
    );
}

#[tokio::test]
async fn reads_raw_utf8_content_disposition_like_node() {
    let server = TestServer::start().await;
    server.set_file(
        "/raw",
        FileSpec {
            content_disposition: Some("attachment; filename=\"über.txt\"".into()),
            ..FileSpec::new(vec![0u8; 10])
        },
    );
    let info = probe_url(&server, "/raw").await.unwrap();
    assert_eq!(info.filename.as_deref(), Some("über.txt"));
}

#[tokio::test]
async fn follows_redirects() {
    let server = TestServer::start().await;
    server.set_file("/final/f.zip", FileSpec::new(vec![0u8; 10]));
    server.set_file(
        "/go",
        FileSpec {
            redirect_to: Some("/final/f.zip".into()),
            ..FileSpec::new(Vec::new())
        },
    );
    let info = probe_url(&server, "/go").await.unwrap();
    let log = server.requests();
    assert_eq!(log.len(), 2);
    assert_eq!(log[1].path, "/final/f.zip");
    assert_eq!(log[1].range.as_deref(), Some("bytes=0-0"));
    assert_eq!(info.final_url, server.url("/final/f.zip"));
    assert_eq!(info.filename.as_deref(), Some("f.zip"));
}

#[tokio::test]
async fn treats_an_empty_file_as_size_0() {
    let server = TestServer::start().await;
    server.set_file("/empty", FileSpec::new(Vec::new()));
    let info = probe_url(&server, "/empty").await.unwrap();
    assert_eq!(info.size, Some(0));
    assert!(!info.resumable);
}

#[tokio::test]
async fn fails_with_http_error_for_4xx() {
    let server = TestServer::start().await;
    server.set_status("/gone", 404);
    let err = probe_url(&server, "/gone").await.unwrap_err();
    assert!(matches!(err, EngineError::Http(404)), "{err:?}");
    assert_eq!(
        err.describe(),
        "The server could not find the file (404). The link may have expired."
    );
}

#[tokio::test]
async fn probe_can_be_cancelled() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", silent.local_addr().unwrap());
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let err = turbodl_core::engine::probe::probe_cancellable(
        &HttpClient::new(),
        &url,
        &none(),
        TIMEOUT,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, EngineError::Aborted), "{err:?}");
}

#[tokio::test]
async fn probe_times_out() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", silent.local_addr().unwrap());
    let err = probe(
        &HttpClient::new(),
        &url,
        &none(),
        Duration::from_millis(200),
    )
    .await
    .unwrap_err();
    assert_eq!(err.describe(), "The server is not responding (timeout).");
}

// request

#[tokio::test]
async fn sends_identity_encoding_and_caller_headers() {
    let server = TestServer::start().await;
    server.set_file("/h", FileSpec::new(vec![0u8; 10]));
    let extra = headers(&[("Referer", "https://site.example/"), ("Cookie", "a=1")]);
    HttpClient::new()
        .get(&server.url("/h"), &extra, None, &CancellationToken::new())
        .await
        .unwrap();
    let req = &server.requests()[0];
    assert_eq!(req.header("accept-encoding"), Some("identity"));
    assert_eq!(req.header("referer"), Some("https://site.example/"));
    assert_eq!(req.header("cookie"), Some("a=1"));
    assert_eq!(req.header("user-agent"), Some(DEFAULT_USER_AGENT));
    assert!(DEFAULT_USER_AGENT.contains("Mozilla/5.0"));
}

/// Like Node: characters up to U+00FF go out as single latin1 bytes.
#[tokio::test]
async fn sends_latin1_header_values_as_single_bytes() {
    let server = TestServer::start().await;
    server.set_file("/h", FileSpec::new(vec![0u8; 10]));
    let extra = headers(&[("Cookie", "name=M\u{fc}ller")]);
    HttpClient::new()
        .get(&server.url("/h"), &extra, None, &CancellationToken::new())
        .await
        .unwrap();
    let req = &server.requests()[0];
    let cookie = req
        .headers
        .get("cookie")
        .expect("the Cookie header arrives");
    assert_eq!(cookie.as_bytes(), b"name=M\xfcller");
}

/// Like Node: a character above U+00FF (or a control character) fails the request.
#[tokio::test]
async fn header_values_node_cannot_send_fail_the_request() {
    let server = TestServer::start().await;
    server.set_file("/h", FileSpec::new(vec![0u8; 10]));
    let client = HttpClient::new();
    let cancel = CancellationToken::new();
    for value in ["a=\u{11f}", "a=1\r\nX-Evil: 1", "a=\u{7f}"] {
        let extra = headers(&[("Cookie", value)]);
        let err = client
            .get(&server.url("/h"), &extra, None, &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, EngineError::Network { code: None, .. }),
            "{err:?}"
        );
        assert_eq!(
            err.describe(),
            "Invalid character in header content [\"Cookie\"]"
        );
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn sends_the_range_header() {
    let server = TestServer::start().await;
    server.set_file("/r", FileSpec::new(vec![7u8; 100]));
    let client = HttpClient::new();
    let cancel = CancellationToken::new();
    let res = client
        .get(&server.url("/r"), &none(), Some((10, Some(19))), &cancel)
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 206);
    assert_eq!(res.bytes().await.unwrap().len(), 10);
    client
        .get(&server.url("/r"), &none(), Some((50, None)), &cancel)
        .await
        .unwrap();
    let ranges: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.range.clone().unwrap())
        .collect();
    assert_eq!(ranges, ["bytes=10-19", "bytes=50-"]);
}

#[tokio::test]
async fn drops_cookies_on_a_cross_host_redirect() {
    let server = TestServer::start().await;
    server.set_file("/target", FileSpec::new(vec![0u8; 10]));
    let cross_host = server.url("/target").replace("127.0.0.1", "localhost");
    server.set_file(
        "/jump",
        FileSpec {
            redirect_to: Some(cross_host),
            ..FileSpec::new(Vec::new())
        },
    );
    HttpClient::new()
        .get(
            &server.url("/jump"),
            &headers(&[("Cookie", "secret=1")]),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let log = server.requests();
    assert_eq!(log[0].header("cookie"), Some("secret=1"));
    assert_eq!(log[1].header("cookie"), None);
}

#[tokio::test]
async fn keeps_cookies_on_a_same_host_redirect() {
    let server = TestServer::start().await;
    server.set_file("/target", FileSpec::new(vec![0u8; 10]));
    server.set_file(
        "/jump",
        FileSpec {
            redirect_to: Some("/target".into()),
            ..FileSpec::new(Vec::new())
        },
    );
    HttpClient::new()
        .get(
            &server.url("/jump"),
            &headers(&[("Cookie", "keep=1")]),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(server.requests()[1].header("cookie"), Some("keep=1"));
}

#[tokio::test]
async fn gives_up_after_too_many_redirects() {
    let server = TestServer::start().await;
    server.set_file(
        "/loop",
        FileSpec {
            redirect_to: Some("/loop".into()),
            ..FileSpec::new(Vec::new())
        },
    );
    let err = HttpClient::new()
        .get(
            &server.url("/loop"),
            &none(),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.describe(), "Too many redirects.");
    // the original request plus ten redirects
    assert_eq!(server.requests().len(), 11);
}

#[tokio::test]
async fn aborts_while_waiting_for_headers() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", silent.local_addr().unwrap());
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let started = Instant::now();
    let err = HttpClient::new()
        .get(&url, &none(), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Aborted), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(err.describe(), "Cancelled.");
}

#[tokio::test]
async fn aborts_before_sending_when_already_cancelled() {
    let server = TestServer::start().await;
    server.set_file("/h", FileSpec::new(vec![0u8; 10]));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = HttpClient::new()
        .get(&server.url("/h"), &none(), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Aborted));
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn idle_timeout_is_a_network_error() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", silent.local_addr().unwrap());
    let client = HttpClient::with_idle_timeout(Duration::from_millis(200));
    let err = client
        .get(&url, &none(), None, &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Network { code: Some(c), .. } if c == "ETIMEDOUT"),
        "{err:?}"
    );
    assert_eq!(err.describe(), "The server is not responding (timeout).");
}

#[tokio::test]
async fn refused_connection_maps_to_econnrefused() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let err = HttpClient::new()
        .get(
            &format!("http://127.0.0.1:{port}/"),
            &none(),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Network { code: Some(c), .. } if c == "ECONNREFUSED"),
        "{err:?}"
    );
    assert_eq!(err.describe(), "The server refused the connection.");
}

#[tokio::test]
async fn unknown_host_maps_to_enotfound() {
    let err = HttpClient::new()
        .get(
            "http://no-such-host.invalid/",
            &none(),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Network { code: Some(c), .. } if c == "ENOTFOUND"),
        "{err:?}"
    );
    assert_eq!(
        err.describe(),
        "Server not found. Check your internet connection."
    );
}

#[tokio::test]
async fn closed_connection_maps_to_econnreset() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/x", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        drop(socket);
    });
    let err = HttpClient::new()
        .get(&url, &none(), None, &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Network { code: Some(c), .. } if c == "ECONNRESET"),
        "{err:?}"
    );
    assert_eq!(err.describe(), "The connection was lost.");
}

#[tokio::test]
async fn invalid_and_unsupported_addresses_are_network_errors() {
    let client = HttpClient::new();
    let cancel = CancellationToken::new();
    let err = client
        .get("not a url", &none(), None, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.describe(), "Invalid address: not a url");
    let err = client
        .get("ftp://example.com/x", &none(), None, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.describe(), "Unsupported protocol: ftp:");
}

#[test]
fn http_error_messages_are_verbatim() {
    assert!(EngineError::Http(403).describe().contains("403"));
    assert_eq!(
        EngineError::Http(401).describe(),
        "The server requires authentication (401). The link may have expired."
    );
    assert_eq!(
        EngineError::Http(403).describe(),
        "Access denied (403). The link may have expired."
    );
    assert_eq!(
        EngineError::Http(410).describe(),
        "The file is no longer on the server (410)."
    );
    assert_eq!(
        EngineError::Http(416).describe(),
        "The server could not serve the requested range (416)."
    );
    assert_eq!(EngineError::Http(503).describe(), "Server error (503).");
}

#[test]
fn describe_error_matches_the_ts_wording() {
    use std::io::{Error, ErrorKind};
    assert_eq!(
        EngineError::RangeNotSupported.describe(),
        "The server does not support segmented downloads."
    );
    assert_eq!(
        EngineError::Io(Error::from(ErrorKind::PermissionDenied)).describe(),
        "No permission to write to the folder."
    );
    assert_eq!(
        EngineError::Io(Error::from(ErrorKind::StorageFull)).describe(),
        "Not enough disk space."
    );
    assert_eq!(
        EngineError::Io(Error::from(ErrorKind::NotADirectory)).describe(),
        "Could not create the download folder."
    );
    assert_eq!(
        EngineError::Io(Error::from(ErrorKind::AlreadyExists)).describe(),
        "Could not create the download folder."
    );
    assert_eq!(EngineError::Io(Error::other("boom")).describe(), "boom");
}
