use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use turbodl_testkit::{FileSpec, HandlerAnswer, TestServer};

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn serves_ranges_and_logs_them_with_connection_ids() {
    let server = TestServer::start().await;
    let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    server.set_file("/f", FileSpec::new(data.clone()));
    let c = client();
    let res = c
        .get(server.url("/f"))
        .header("Range", "bytes=100-199")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 206);
    assert_eq!(res.headers()["content-range"], "bytes 100-199/1000");
    assert_eq!(res.bytes().await.unwrap().as_ref(), &data[100..200]);
    let res = c.get(server.url("/f?x=1")).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(res.bytes().await.unwrap().len(), 1000);
    let res = c
        .get(server.url("/f"))
        .header("Range", "bytes=5000-")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 416);
    let log = server.requests();
    assert_eq!(log[0].range.as_deref(), Some("bytes=100-199"));
    assert_eq!(log[1].url, "/f?x=1");
    assert_eq!(log[1].path, "/f");
    // keep-alive: one client, one connection
    assert_eq!(log[0].connection_id, log[1].connection_id);
    assert_eq!(server.connections(), 1);
    assert_eq!(server.bytes_sent(), 1100);
}

#[tokio::test]
async fn separate_clients_get_separate_connection_ids() {
    let server = TestServer::start().await;
    server.set_file("/f", FileSpec::new(vec![0u8; 10]));
    client().get(server.url("/f")).send().await.unwrap();
    client().get(server.url("/f")).send().await.unwrap();
    let log = server.requests();
    assert_ne!(log[0].connection_id, log[1].connection_id);
}

#[tokio::test]
async fn missing_paths_are_404_and_set_status_answers_empty() {
    let server = TestServer::start().await;
    server.set_status("/gone", 410);
    assert_eq!(
        client()
            .get(server.url("/nope"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    let res = client().get(server.url("/gone")).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 410);
    assert!(res.bytes().await.unwrap().is_empty());
}

#[tokio::test]
async fn ranges_off_and_only_for_probe() {
    let server = TestServer::start().await;
    server.set_file(
        "/nr",
        FileSpec {
            ranges: false,
            ..FileSpec::new(vec![1u8; 100])
        },
    );
    server.set_file(
        "/liar",
        FileSpec {
            ranges_only_for_probe: true,
            ..FileSpec::new(vec![1u8; 100])
        },
    );
    let c = client();
    let res = c
        .get(server.url("/nr"))
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert!(res.headers().get("accept-ranges").is_none());
    let res = c
        .get(server.url("/liar"))
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 206);
    let res = c
        .get(server.url("/liar"))
        .header("Range", "bytes=10-20")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(res.bytes().await.unwrap().len(), 100);
}

#[tokio::test]
async fn shifts_the_start_of_every_range_but_the_probe() {
    let server = TestServer::start().await;
    let data: Vec<u8> = (0..100u8).collect();
    server.set_file(
        "/shift",
        FileSpec {
            shift_range_start: Some(5),
            ..FileSpec::new(data.clone())
        },
    );
    let c = client();
    let res = c
        .get(server.url("/shift"))
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 206);
    assert_eq!(res.headers()["content-range"], "bytes 0-0/100");
    let res = c
        .get(server.url("/shift"))
        .header("Range", "bytes=10-19")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 206);
    assert_eq!(res.headers()["content-range"], "bytes 15-19/100");
    assert_eq!(res.bytes().await.unwrap().as_ref(), &data[15..20]);
    let res = c
        .get(server.url("/shift"))
        .header("Range", "bytes=98-")
        .send()
        .await
        .unwrap();
    assert_eq!(res.headers()["content-range"], "bytes 99-99/100");
    let res = c.get(server.url("/shift")).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(res.bytes().await.unwrap().as_ref(), &data[..]);
}

#[tokio::test]
async fn throttles_per_response() {
    let server = TestServer::start().await;
    server.set_file(
        "/slow",
        FileSpec {
            throttle_bytes_per_sec: Some(100_000),
            ..FileSpec::new(vec![0u8; 50_000])
        },
    );
    let started = Instant::now();
    let body = client()
        .get(server.url("/slow"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.len(), 50_000);
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn throttle_can_depend_on_the_range_start() {
    let server = TestServer::start().await;
    let by_start: turbodl_testkit::ThrottleFn =
        Arc::new(|start| if start == 0 { 64_000_000 } else { 100_000 });
    server.set_file(
        "/t",
        FileSpec {
            throttle_by_range_start: Some(by_start),
            ..FileSpec::new(vec![0u8; 50_000])
        },
    );
    let c = client();
    let t = Instant::now();
    c.get(server.url("/t"))
        .header("Range", "bytes=0-")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(t.elapsed() < Duration::from_millis(300));
    let t = Instant::now();
    c.get(server.url("/t"))
        .header("Range", "bytes=1-")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(t.elapsed() >= Duration::from_millis(300));
}

#[tokio::test]
async fn drops_the_connection_after_n_bytes_for_the_first_responses_only() {
    let server = TestServer::start().await;
    server.set_file(
        "/d",
        FileSpec {
            drop_after: Some(1000),
            drop_count: 2,
            ..FileSpec::new(vec![9u8; 5000])
        },
    );
    for _ in 0..2 {
        let res = client().get(server.url("/d")).send().await.unwrap();
        assert!(res.bytes().await.is_err(), "body should be cut short");
    }
    let body = client()
        .get(server.url("/d"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.len(), 5000);
    assert_eq!(server.bytes_sent(), 1000 + 1000 + 5000);
}

#[tokio::test]
async fn refuses_extra_concurrent_responses_but_not_the_probe() {
    let server = TestServer::start().await;
    server.set_file(
        "/cap",
        FileSpec {
            throttle_bytes_per_sec: Some(50_000),
            refuse_extra_connections: Some((2, 403)),
            ..FileSpec::new(vec![0u8; 100_000])
        },
    );
    let url = server.url("/cap");
    let a = client().get(&url).send().await.unwrap();
    let b = client().get(&url).send().await.unwrap();
    assert_eq!(a.status().as_u16(), 200);
    assert_eq!(b.status().as_u16(), 200);
    let refused = client().get(&url).send().await.unwrap();
    assert_eq!(refused.status().as_u16(), 403);
    let probe = client()
        .get(&url)
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status().as_u16(), 206);
    assert_eq!(server.refused(), 1);
    assert_eq!(server.max_concurrent(), 3);
    drop((a, b));
}

#[tokio::test]
async fn refusal_with_status_200_serves_the_whole_file() {
    let server = TestServer::start().await;
    server.set_file(
        "/cap",
        FileSpec {
            refuse_extra_connections: Some((0, 200)),
            ..FileSpec::new(vec![3u8; 500])
        },
    );
    let res = client()
        .get(server.url("/cap"))
        .header("Range", "bytes=10-20")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(res.bytes().await.unwrap().len(), 500);
}

#[tokio::test]
async fn max_concurrent_counts_overlapping_responses() {
    let server = TestServer::start().await;
    server.set_file(
        "/f",
        FileSpec {
            throttle_bytes_per_sec: Some(100_000),
            ..FileSpec::new(vec![0u8; 50_000])
        },
    );
    let url = server.url("/f");
    let fetch = || async {
        client()
            .get(&url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .len()
    };
    let (a, b) = tokio::join!(fetch(), fetch());
    assert_eq!((a, b), (50_000, 50_000));
    assert_eq!(server.max_concurrent(), 2);
}

#[tokio::test]
async fn redirects_headers_and_chunked_bodies() {
    let server = TestServer::start().await;
    server.set_file(
        "/f",
        FileSpec {
            omit_length: true,
            etag: Some("\"e\"".into()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
            content_disposition: Some("attachment; filename=\"x.bin\"".into()),
            ..FileSpec::new(vec![0u8; 3000])
        },
    );
    server.set_file(
        "/r",
        FileSpec {
            redirect_to: Some("/f".into()),
            ..FileSpec::new(Vec::new())
        },
    );
    let no_redirect = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = no_redirect.get(server.url("/r")).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 302);
    assert_eq!(res.headers()["location"], "/f");
    let res = client().get(server.url("/r")).send().await.unwrap();
    assert!(res.content_length().is_none());
    assert_eq!(res.headers()["etag"], "\"e\"");
    assert_eq!(
        res.headers()["last-modified"],
        "Wed, 21 Oct 2015 07:28:00 GMT"
    );
    assert_eq!(
        res.headers()["content-disposition"],
        "attachment; filename=\"x.bin\""
    );
    assert_eq!(res.bytes().await.unwrap().len(), 3000);
}

#[tokio::test]
async fn post_handlers_answer_from_the_body() {
    let server = TestServer::start().await;
    server.set_handler("/echo", |body| HandlerAnswer {
        status: Some(201),
        data: body.to_uppercase().into_bytes(),
        content_type: None,
    });
    let res = client()
        .post(server.url("/echo"))
        .body("hello")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 201);
    assert_eq!(res.headers()["content-type"], "application/json");
    assert_eq!(res.text().await.unwrap(), "HELLO");
}

#[tokio::test]
async fn close_destroys_open_connections() {
    let server = TestServer::start().await;
    server.set_file(
        "/slow",
        FileSpec {
            throttle_bytes_per_sec: Some(1000),
            ..FileSpec::new(vec![0u8; 100_000])
        },
    );
    let res = client().get(server.url("/slow")).send().await.unwrap();
    server.close().await;
    assert!(
        tokio::time::timeout(Duration::from_secs(5), res.bytes())
            .await
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn the_tls_server_has_a_certificate_nobody_trusts() {
    let server = TestServer::start_tls().await;
    assert!(server.url("/f").starts_with("https://127.0.0.1:"));
    server.set_file("/f", FileSpec::new(b"secret".to_vec()));
    // a client that checks certificates refuses it before any request is made
    assert!(client().get(server.url("/f")).send().await.is_err());
    assert!(server.requests().is_empty());
    // one that doesn't check gets the file
    let trusting = Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let res = trusting.get(server.url("/f")).send().await.unwrap();
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"secret");
}
