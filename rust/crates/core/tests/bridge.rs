use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use reqwest::header::{CONTENT_TYPE, HOST, ORIGIN};
use serde_json::{Value, json};
use turbodl_core::bridge::{BridgeHandlers, BridgeServer};
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::model::{
    BridgeConfig, CaptureSource, DownloadRequest, DownloadResponse, MediaRequest, SameSite,
};

struct Recorder {
    downloads: Mutex<Vec<DownloadRequest>>,
    media: Mutex<Vec<MediaRequest>>,
    accept: Mutex<bool>,
    media_error: Mutex<Option<String>>,
}

impl Recorder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            downloads: Mutex::new(Vec::new()),
            media: Mutex::new(Vec::new()),
            accept: Mutex::new(true),
            media_error: Mutex::new(None),
        })
    }
}

#[async_trait]
impl BridgeHandlers for Recorder {
    fn version(&self) -> String {
        "1.2.3".into()
    }
    fn allowed_origin(&self) -> String {
        EXTENSION_ORIGIN.into()
    }
    fn config(&self) -> BridgeConfig {
        BridgeConfig {
            capture_enabled: true,
            capture_extensions: vec!["zip".into()],
            min_capture_size: 0,
        }
    }
    async fn on_download(&self, req: DownloadRequest) -> DownloadResponse {
        self.downloads.lock().unwrap().push(req);
        if *self.accept.lock().unwrap() {
            DownloadResponse::accepted()
        } else {
            DownloadResponse::rejected("probe failed")
        }
    }
    async fn on_media(&self, req: MediaRequest) -> Result<(), String> {
        self.media.lock().unwrap().push(req);
        match self.media_error.lock().unwrap().clone() {
            Some(msg) => Err(msg),
            None => Ok(()),
        }
    }
}

struct Fixture {
    server: BridgeServer,
    rec: Arc<Recorder>,
    port: u16,
    client: reqwest::Client,
}

async fn fixture() -> Fixture {
    let rec = Recorder::new();
    let server = BridgeServer::listen(rec.clone(), 0).await.unwrap();
    let port = server.port();
    Fixture {
        server,
        rec,
        port,
        client: reqwest::Client::new(),
    }
}

#[derive(Default)]
struct Call<'a> {
    method: Option<&'a str>,
    /// `None` = the default extension origin, `Some(None)` = no Origin header.
    origin: Option<Option<&'a str>>,
    host: Option<String>,
    body: Option<String>,
    content_type: Option<&'a str>,
}

struct Reply {
    status: u16,
    json: Value,
    headers: reqwest::header::HeaderMap,
}

impl Fixture {
    async fn call(&self, path: &str, o: Call<'_>) -> Reply {
        let method = reqwest::Method::from_bytes(o.method.unwrap_or("GET").as_bytes()).unwrap();
        let mut req = self
            .client
            .request(method, format!("http://127.0.0.1:{}{path}", self.port));
        req = req.header(
            HOST,
            o.host.unwrap_or_else(|| format!("127.0.0.1:{}", self.port)),
        );
        match o.origin {
            None => req = req.header(ORIGIN, EXTENSION_ORIGIN),
            Some(Some(origin)) => req = req.header(ORIGIN, origin),
            Some(None) => {}
        }
        if let Some(body) = o.body {
            req = req
                .header(CONTENT_TYPE, o.content_type.unwrap_or("application/json"))
                .body(body);
        }
        let res = req.send().await.unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let text = res.text().await.unwrap();
        let json = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        Reply {
            status,
            json,
            headers,
        }
    }

    async fn post(&self, path: &str, body: Value) -> Reply {
        self.call(path, post_call(&body.to_string())).await
    }

    fn downloads(&self) -> Vec<DownloadRequest> {
        self.rec.downloads.lock().unwrap().clone()
    }
    fn media(&self) -> Vec<MediaRequest> {
        self.rec.media.lock().unwrap().clone()
    }
}

fn config_json() -> Value {
    json!({"captureEnabled": true, "captureExtensions": ["zip"], "minCaptureSize": 0})
}

fn ping_json() -> Value {
    json!({"app": "turbodl", "version": "1.2.3"})
}

fn post_call(body: &str) -> Call<'_> {
    Call {
        method: Some("POST"),
        body: Some(body.to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn answers_ping_and_config_for_the_extension() {
    let f = fixture().await;
    let ping = f.call("/v1/ping", Call::default()).await;
    assert_eq!((ping.status, ping.json), (200, ping_json()));
    assert_eq!(
        f.call("/v1/config", Call::default()).await.json,
        config_json()
    );
}

#[tokio::test]
async fn answers_ping_and_config_over_post() {
    let f = fixture().await;
    let ping = f.call("/v1/ping", post_call("{}")).await;
    assert_eq!((ping.status, ping.json), (200, ping_json()));
    assert_eq!(
        f.call("/v1/config", post_call("{}")).await.json,
        config_json()
    );
}

#[tokio::test]
async fn every_json_answer_carries_cors_headers() {
    let f = fixture().await;
    let ok = f.call("/v1/ping", Call::default()).await;
    assert_eq!(ok.headers["access-control-allow-origin"], EXTENSION_ORIGIN);
    assert_eq!(ok.headers["vary"], "Origin");
    assert_eq!(
        ok.headers["content-type"],
        "application/json; charset=utf-8"
    );
    // refused answers name the pinned origin, never the caller's
    let refused = f
        .call(
            "/v1/ping",
            Call {
                origin: Some(Some("https://evil.example")),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json, json!({"error": "origin"}));
    assert_eq!(
        refused.headers["access-control-allow-origin"],
        EXTENSION_ORIGIN
    );
    assert_eq!(refused.headers["vary"], "Origin");
}

#[tokio::test]
async fn options_preflight_answers_204_with_cors_headers() {
    let f = fixture().await;
    let res = f
        .call(
            "/v1/downloads",
            Call {
                method: Some("OPTIONS"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(res.status, 204);
    assert_eq!(res.headers["access-control-allow-origin"], EXTENSION_ORIGIN);
    assert_eq!(res.headers["access-control-allow-methods"], "GET, POST");
    assert_eq!(res.headers["access-control-allow-headers"], "Content-Type");
    assert_eq!(res.headers["access-control-max-age"], "600");
    // a foreign origin is refused even on a preflight
    let evil = f
        .call(
            "/v1/downloads",
            Call {
                method: Some("OPTIONS"),
                origin: Some(Some("https://evil.example")),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(evil.status, 403);
}

#[tokio::test]
async fn accepts_the_firefox_build_whose_origin_id_is_random_per_profile() {
    let f = fixture().await;
    let moz = "moz-extension://11111111-2222-3333-4444-555555555555";
    let res = f
        .call(
            "/v1/ping",
            Call {
                method: Some("POST"),
                origin: Some(Some(moz)),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(res.status, 200);
    assert_eq!(res.headers["access-control-allow-origin"], moz);
    let bad = f
        .call(
            "/v1/ping",
            Call {
                origin: Some(Some("moz-extension://not-a-uuid")),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(bad.status, 403);
}

#[tokio::test]
async fn rejects_other_origins_and_missing_origins() {
    let f = fixture().await;
    let evil = Call {
        origin: Some(Some("https://evil.example")),
        ..Default::default()
    };
    assert_eq!(f.call("/v1/ping", evil).await.status, 403);
    let none = Call {
        origin: Some(None),
        ..Default::default()
    };
    assert_eq!(f.call("/v1/ping", none).await.status, 403);
}

#[tokio::test]
async fn rejects_foreign_host_headers() {
    let f = fixture().await;
    let evil = Call {
        host: Some(format!("evil.example:{}", f.port)),
        ..Default::default()
    };
    let res = f.call("/v1/ping", evil).await;
    assert_eq!((res.status, res.json), (403, json!({"error": "host"})));
    let local = Call {
        host: Some(format!("localhost:{}", f.port)),
        ..Default::default()
    };
    assert_eq!(f.call("/v1/ping", local).await.status, 200);
}

#[tokio::test]
async fn accepts_a_valid_download_request() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/downloads",
            json!({"url": "https://x.com/a.zip", "referrer": "https://x.com/", "cookies": "a=1", "fileSize": 10, "source": "intercept", "extra": 1}),
        )
        .await;
    assert_eq!((res.status, res.json), (202, json!({"accepted": true})));
    assert_eq!(
        f.downloads(),
        vec![DownloadRequest {
            url: "https://x.com/a.zip".into(),
            referrer: Some("https://x.com/".into()),
            cookies: Some("a=1".into()),
            user_agent: None,
            filename: None,
            file_size: Some(10),
            mime: None,
            source: CaptureSource::Intercept,
            cookie_jar: None,
        }]
    );
}

#[tokio::test]
async fn returns_422_when_the_app_declines() {
    let f = fixture().await;
    *f.rec.accept.lock().unwrap() = false;
    let res = f
        .post(
            "/v1/downloads",
            json!({"url": "https://x.com/a.zip", "source": "intercept"}),
        )
        .await;
    assert_eq!(
        (res.status, res.json),
        (422, json!({"accepted": false, "reason": "probe failed"}))
    );
}

#[tokio::test]
async fn validates_bodies() {
    let f = fixture().await;
    let bad_url = f
        .post("/v1/downloads", json!({"url": "javascript:alert(1)"}))
        .await;
    assert_eq!(
        (bad_url.status, bad_url.json),
        (400, json!({"error": "url"}))
    );
    let not_json = f.call("/v1/downloads", post_call("{nope")).await;
    assert_eq!(
        (not_json.status, not_json.json),
        (400, json!({"error": "json"}))
    );
    let array = f.call("/v1/downloads", post_call("[1]")).await;
    assert_eq!((array.status, array.json), (400, json!({"error": "body"})));
    let wrong_type = f
        .call(
            "/v1/downloads",
            Call {
                method: Some("POST"),
                body: Some("{}".into()),
                content_type: Some("text/plain"),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        (wrong_type.status, wrong_type.json),
        (415, json!({"error": "content-type"}))
    );
    let big = format!("{{\"url\":\"https://x.com/{}\"}}", "a".repeat(1_100_000));
    let too_big = f.call("/v1/downloads", post_call(&big)).await;
    assert_eq!(
        (too_big.status, too_big.json),
        (413, json!({"error": "too large"}))
    );
    assert!(f.downloads().is_empty());
}

#[tokio::test]
async fn accepts_media_requests_and_drops_invalid_items() {
    let f = fixture().await;
    let res = f
        .post(
            "/v1/media",
            json!({
                "pageUrl": "https://video.example/watch?v=1",
                "title": "Clip",
                "items": [
                    {"url": "https://cdn.example/a.m3u8", "kind": "hls", "size": 10},
                    {"url": "blob:https://video.example/1", "kind": "file"},
                    {"url": "https://cdn.example/b.mp4", "kind": "weird"},
                ],
            }),
        )
        .await;
    assert_eq!((res.status, res.json), (202, json!({"accepted": true})));
    let media = f.media();
    assert_eq!(
        serde_json::to_value(&media[0]).unwrap(),
        json!({"pageUrl": "https://video.example/watch?v=1", "title": "Clip", "items": [{"url": "https://cdn.example/a.m3u8", "kind": "hls", "size": 10}]})
    );
}

#[tokio::test]
async fn media_handler_error_becomes_501() {
    let f = fixture().await;
    *f.rec.media_error.lock().unwrap() = Some("video engine missing".into());
    let res = f
        .post(
            "/v1/media",
            json!({"pageUrl": "https://video.example/", "items": []}),
        )
        .await;
    assert_eq!(
        (res.status, res.json),
        (501, json!({"error": "video engine missing"}))
    );
}

#[tokio::test]
async fn keeps_valid_browser_cookies_and_drops_broken_ones() {
    let f = fixture().await;
    let good = json!({"domain": ".youtube.com", "hostOnly": false, "path": "/", "secure": true, "expires": 1999999999, "name": "SID", "value": "a=b"});
    let with = |k: &str, v: Value| {
        let mut c = good.clone();
        c[k] = v;
        c
    };
    let res = f
        .post(
            "/v1/media",
            json!({
                "pageUrl": "https://www.youtube.com/watch?v=1",
                "title": "Clip",
                "items": [],
                "cookieJar": [
                    good,
                    with("value", json!("a\tb")),
                    with("name", json!("NL\n")),
                    with("domain", json!("evil.com/x")),
                    with("path", json!("nope")),
                    with("expires", json!(-1)),
                    with("secure", json!("yes")),
                    with("name", json!("")),
                    "junk",
                ],
            }),
        )
        .await;
    assert_eq!(res.status, 202);
    let jar = serde_json::to_value(f.media()[0].cookie_jar.clone().unwrap()).unwrap();
    // expires is an f64 in the model: compare numbers, not their JSON spelling
    assert_eq!(jar.as_array().unwrap().len(), 1);
    assert_eq!(jar[0]["expires"].as_f64(), Some(1999999999.0));
    assert_eq!(jar[0]["domain"], ".youtube.com");
    assert_eq!(jar[0]["name"], "SID");
    assert_eq!(jar[0]["value"], "a=b");
    assert_eq!(jar[0]["secure"], true);
    assert_eq!(jar[0]["hostOnly"], false);
    assert!(jar[0].get("httpOnly").is_none());
    assert!(jar[0].get("sameSite").is_none());
}

#[tokio::test]
async fn accepts_browser_cookies_with_a_download_request_and_caps_their_number() {
    let f = fixture().await;
    let jar: Vec<Value> = (0..400)
        .map(|i| json!({"domain": "x.com", "hostOnly": true, "path": "/", "secure": false, "expires": 0, "name": format!("c{i}"), "value": "1"}))
        .collect();
    f.post(
        "/v1/downloads",
        json!({"url": "https://x.com/watch", "source": "context-menu", "cookieJar": jar}),
    )
    .await;
    let cookie_jar = f.downloads()[0].cookie_jar.clone().unwrap();
    assert_eq!(cookie_jar.len(), 300);
    assert_eq!(cookie_jar[0].expires, 0.0);
}

#[tokio::test]
async fn keeps_http_only_and_same_site_and_drops_unknown_same_site_values() {
    let f = fixture().await;
    let cookie = json!({"domain": ".instagram.com", "hostOnly": false, "path": "/", "secure": true, "expires": 0, "name": "sessionid", "value": "s"});
    let mut a = cookie.clone();
    a["httpOnly"] = json!(true);
    a["sameSite"] = json!("lax");
    let mut b = cookie.clone();
    b["name"] = json!("b");
    b["sameSite"] = json!("weird");
    f.post(
        "/v1/downloads",
        json!({"url": "https://www.instagram.com/p/C1/", "source": "context-menu", "cookieJar": [a, b]}),
    )
    .await;
    let downloads = f.downloads();
    let jar = downloads[0].cookie_jar.clone().unwrap();
    assert_eq!(jar[0].http_only, Some(true));
    assert_eq!(jar[0].same_site, Some(SameSite::Lax));
    assert_eq!(jar[1].same_site, None);
    assert_eq!(downloads[0].source, CaptureSource::ContextMenu);
}

#[tokio::test]
async fn does_not_let_the_extension_claim_the_clipboard_source() {
    let f = fixture().await;
    f.post(
        "/v1/downloads",
        json!({"url": "https://x.com/a.zip", "source": "clipboard"}),
    )
    .await;
    assert_eq!(f.downloads()[0].source, CaptureSource::Intercept);
}

#[tokio::test]
async fn untrusted_sizes_are_left_out_not_fatal() {
    let f = fixture().await;
    for size in [json!(-5), json!(0), json!("12"), json!(null), json!(true)] {
        let res = f
            .post(
                "/v1/downloads",
                json!({"url": "https://x.com/a.zip", "fileSize": size}),
            )
            .await;
        assert_eq!(res.status, 202);
    }
    assert!(f.downloads().iter().all(|d| d.file_size.is_none()));
    f.post(
        "/v1/downloads",
        json!({"url": "https://x.com/a.zip", "fileSize": 10.6}),
    )
    .await;
    assert_eq!(f.downloads().last().unwrap().file_size, Some(11));
}

#[tokio::test]
async fn returns_404_for_unknown_paths_and_the_token_api() {
    let f = fixture().await;
    for path in ["/v1/nope", "/v1/info", "/v1/jobs", "/v1/jobs/x"] {
        let res = f.call(path, Call::default()).await;
        assert_eq!(
            (res.status, res.json),
            (404, json!({"error": "not found"})),
            "{path}"
        );
    }
    // GET on a POST-only path; query strings are ignored for routing
    assert_eq!(f.call("/v1/downloads", Call::default()).await.status, 404);
    assert_eq!(f.call("/v1/ping?x=1", Call::default()).await.status, 200);
}

#[tokio::test]
async fn fails_to_listen_on_a_busy_port() {
    let f = fixture().await;
    let err = BridgeServer::listen(Recorder::new(), f.port)
        .await
        .err()
        .expect("busy port must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
}

#[tokio::test]
async fn close_stops_accepting() {
    let mut f = fixture().await;
    assert_eq!(f.call("/v1/ping", Call::default()).await.status, 200);
    f.server.close().await;
    let res = f
        .client
        .get(format!("http://127.0.0.1:{}/v1/ping", f.port))
        .send()
        .await;
    assert!(res.is_err());
}
