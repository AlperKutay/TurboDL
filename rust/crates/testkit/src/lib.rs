//! A scriptable HTTP file server for TurboDL's tests (port of `apps/desktop/test/fixtures/test-server.ts`).
//!
//! It binds `127.0.0.1:0`, serves in-memory files with optional range support, throttling, dropped
//! connections, redirects, connection limits and POST handlers, and records every request.

pub mod fake_ffmpeg;
pub mod fake_telegram;
pub mod process;

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Extension, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// Bytes per second chosen from the start of the requested range.
pub type ThrottleFn = Arc<dyn Fn(u64) -> u64 + Send + Sync>;

/// What the server answers for one path.
#[derive(Clone)]
pub struct FileSpec {
    pub data: Vec<u8>,
    /// Honour Range requests (`new` sets true).
    pub ranges: bool,
    /// Honour only the `bytes=0-0` probe range; answer every other range with 200.
    pub ranges_only_for_probe: bool,
    /// Answer every range but the `bytes=0-0` probe from this many bytes later than asked (at most
    /// the range's last byte); the `Content-Range` and the body agree.
    pub shift_range_start: Option<u64>,
    pub content_type: Option<String>,
    pub content_disposition: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Bytes per second per response.
    pub throttle_bytes_per_sec: Option<u64>,
    /// Like `throttle_bytes_per_sec`, chosen from the requested range start (wins when both are set).
    pub throttle_by_range_start: Option<ThrottleFn>,
    /// Abort the connection after this many body bytes, for the first `drop_count` responses.
    pub drop_after: Option<u64>,
    /// How many responses `drop_after` applies to (`new` sets 1).
    pub drop_count: usize,
    /// Answer with this status and an empty body.
    pub status: Option<u16>,
    /// Answer the first `count` requests with the status and an empty body, then serve the file.
    pub refuse_first: Option<(usize, u16)>,
    /// Answer 302 to this absolute URL or path.
    pub redirect_to: Option<String>,
    /// Send no Content-Length (chunked).
    pub omit_length: bool,
    /// Serve at most `count` responses at once (the `bytes=0-0` probe is exempt); refuse the rest
    /// with the status (200 = the whole file).
    pub refuse_extra_connections: Option<(usize, u16)>,
    /// More response headers (`Set-Cookie`, say), each added as it is.
    pub headers: Vec<(String, String)>,
    /// Wait this long before answering at all.
    pub delay: Option<Duration>,
}

impl FileSpec {
    pub fn new(data: impl Into<Vec<u8>>) -> Self {
        Self {
            data: data.into(),
            ranges: true,
            ranges_only_for_probe: false,
            shift_range_start: None,
            content_type: None,
            content_disposition: None,
            etag: None,
            last_modified: None,
            throttle_bytes_per_sec: None,
            throttle_by_range_start: None,
            drop_after: None,
            drop_count: 1,
            status: None,
            refuse_first: None,
            redirect_to: None,
            omit_length: false,
            refuse_extra_connections: None,
            headers: Vec::new(),
            delay: None,
        }
    }
}

/// One request the server received.
#[derive(Debug, Clone)]
pub struct RequestLog {
    pub method: String,
    pub path: String,
    /// Path with the query string.
    pub url: String,
    pub range: Option<String>,
    pub headers: HeaderMap,
    /// Counts accepted TCP connections from 1; requests on one keep-alive connection share it.
    pub connection_id: u64,
}

impl RequestLog {
    /// A request header as text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// What a POST handler answers, from the request body.
pub struct HandlerAnswer {
    pub status: Option<u16>,
    pub data: Vec<u8>,
    pub content_type: Option<String>,
}

type Handler = Arc<dyn Fn(&str) -> HandlerAnswer + Send + Sync>;

struct FileEntry {
    spec: FileSpec,
    data: Arc<Vec<u8>>,
    served: AtomicUsize,
    active: AtomicUsize,
    /// Requests answered so far (for `refuse_first`).
    asked: AtomicUsize,
}

#[derive(Default)]
struct Shared {
    files: Mutex<HashMap<String, Arc<FileEntry>>>,
    handlers: Mutex<HashMap<String, Handler>>,
    log: Mutex<Vec<RequestLog>>,
    active: AtomicUsize,
    max_concurrent: AtomicUsize,
    bytes_sent: AtomicU64,
    connections: AtomicU64,
    refused: AtomicUsize,
}

#[derive(Clone, Copy)]
struct ConnId(u64);

pub struct TestServer {
    port: u16,
    tls: bool,
    shared: Arc<Shared>,
    shutdown: CancellationToken,
    accept_task: Option<tokio::task::JoinHandle<()>>,
}

impl TestServer {
    pub async fn start() -> TestServer {
        Self::start_with(None).await
    }

    /// The same server over HTTPS, with a self-signed certificate no browser trusts: a leaf (not a CA) for
    /// 127.0.0.1 and localhost, valid for a day, made in memory for this server and never written anywhere.
    pub async fn start_tls() -> TestServer {
        use rcgen::{CertificateParams, IsCa, KeyPair, SanType};
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        let mut params =
            CertificateParams::new(vec!["localhost".to_string()]).expect("certificate names");
        params
            .subject_alt_names
            .push(SanType::IpAddress(std::net::Ipv4Addr::LOCALHOST.into()));
        params.is_ca = IsCa::ExplicitNoCa;
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::hours(1);
        params.not_after = now + time::Duration::days(1);
        let key = KeyPair::generate().expect("a key");
        let cert = params.self_signed(&key).expect("a certificate");
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .expect("test certificate");
        Self::start_with(Some(tokio_rustls::TlsAcceptor::from(Arc::new(config)))).await
    }

    async fn start_with(tls: Option<tokio_rustls::TlsAcceptor>) -> TestServer {
        let secure = tls.is_some();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let port = listener.local_addr().expect("local addr").port();
        let shared = Arc::new(Shared::default());
        let shutdown = CancellationToken::new();
        let app = Router::new().fallback(handle).with_state(shared.clone());

        let accept_task = tokio::spawn({
            let shared = shared.clone();
            let shutdown = shutdown.clone();
            async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { continue };
                            let id = shared.connections.fetch_add(1, Ordering::SeqCst) + 1;
                            let service = TowerToHyperService::new(
                                app.clone().layer(Extension(ConnId(id))),
                            );
                            while connections.try_join_next().is_some() {}
                            let tls = tls.clone();
                            connections.spawn(async move {
                                let builder = Builder::new(TokioExecutor::new());
                                match tls {
                                    Some(tls) => {
                                        // a client that refuses the certificate ends the handshake here
                                        let Ok(stream) = tls.accept(stream).await else { return };
                                        let _ = builder.serve_connection(TokioIo::new(stream), service).await;
                                    }
                                    None => {
                                        let _ = builder.serve_connection(TokioIo::new(stream), service).await;
                                    }
                                }
                            });
                        }
                    }
                }
                // Dropping the set aborts every open connection, like destroying the sockets.
                drop(connections);
            }
        });
        TestServer {
            port,
            tls: secure,
            shared,
            shutdown,
            accept_task: Some(accept_task),
        }
    }

    pub fn url(&self, path: &str) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}{path}", self.port)
    }

    pub fn set_file(&self, path: &str, spec: FileSpec) {
        let entry = FileEntry {
            data: Arc::new(spec.data.clone()),
            spec,
            served: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            asked: AtomicUsize::new(0),
        };
        self.shared
            .files
            .lock()
            .unwrap()
            .insert(path.to_string(), Arc::new(entry));
    }

    /// Answer `path` with this status and an empty body.
    pub fn set_status(&self, path: &str, status: u16) {
        self.set_file(
            path,
            FileSpec {
                status: Some(status),
                ..FileSpec::new(Vec::new())
            },
        );
    }

    /// Answer POSTs to `path` from their body.
    pub fn set_handler(
        &self,
        path: &str,
        handler: impl Fn(&str) -> HandlerAnswer + Send + Sync + 'static,
    ) {
        self.shared
            .handlers
            .lock()
            .unwrap()
            .insert(path.to_string(), Arc::new(handler));
    }

    pub fn requests(&self) -> Vec<RequestLog> {
        self.shared.log.lock().unwrap().clone()
    }

    /// Most responses in flight at once.
    pub fn max_concurrent(&self) -> usize {
        self.shared.max_concurrent.load(Ordering::SeqCst)
    }

    pub fn bytes_sent(&self) -> u64 {
        self.shared.bytes_sent.load(Ordering::SeqCst)
    }

    /// TCP connections accepted so far (keep-alive reuse keeps this low).
    pub fn connections(&self) -> u64 {
        self.shared.connections.load(Ordering::SeqCst)
    }

    /// Responses refused because of `refuse_extra_connections`.
    pub fn refused(&self) -> usize {
        self.shared.refused.load(Ordering::SeqCst)
    }

    /// Stop accepting and destroy every open connection.
    pub async fn close(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.accept_task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn plain(status: u16) -> Response {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    res
}

fn set_header(res: &mut Response, name: HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_bytes(value.as_bytes()) {
        res.headers_mut().insert(name, v);
    }
}

fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.strip_prefix("bytes=")?;
    let (start, end) = rest.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        None
    } else {
        Some(end.parse().ok()?)
    };
    Some((start, end))
}

struct ActiveGuard {
    shared: Arc<Shared>,
    entry: Arc<FileEntry>,
}

impl ActiveGuard {
    fn new(shared: Arc<Shared>, entry: Arc<FileEntry>) -> Self {
        let now = shared.active.fetch_add(1, Ordering::SeqCst) + 1;
        shared.max_concurrent.fetch_max(now, Ordering::SeqCst);
        entry.active.fetch_add(1, Ordering::SeqCst);
        Self { shared, entry }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.shared.active.fetch_sub(1, Ordering::SeqCst);
        self.entry.active.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Pump {
    shared: Arc<Shared>,
    data: Arc<Vec<u8>>,
    pos: u64,
    end: u64,
    sent: u64,
    drop_at: Option<u64>,
    rate: Option<u64>,
    chunk: u64,
    guard: Option<ActiveGuard>,
    sleep_first: Option<Duration>,
    failed: bool,
}

fn body_stream(pump: Pump) -> Body {
    let stream = futures_util::stream::unfold(pump, |mut p| async move {
        if p.failed || p.pos > p.end {
            return None;
        }
        if let Some(wait) = p.sleep_first.take() {
            tokio::time::sleep(wait).await;
        }
        if p.drop_at.is_some_and(|at| p.sent >= at) {
            // Let hyper flush the headers and the bytes sent so far before the connection is cut.
            tokio::time::sleep(Duration::from_millis(20)).await;
            p.failed = true;
            return Some((
                Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "test server dropped the connection",
                )),
                p,
            ));
        }
        let mut len = p.chunk.min(p.end - p.pos + 1);
        if let Some(at) = p.drop_at {
            len = len.min(at - p.sent);
        }
        let piece = Bytes::copy_from_slice(&p.data[p.pos as usize..(p.pos + len) as usize]);
        p.pos += len;
        p.sent += len;
        p.shared.bytes_sent.fetch_add(len, Ordering::SeqCst);
        // Like a real server, the response stops counting as active once its last byte is written.
        if p.pos > p.end {
            p.guard = None;
        } else if let Some(rate) = p.rate {
            p.sleep_first = Some(Duration::from_secs_f64(len as f64 / rate as f64));
        }
        Some((Ok::<_, io::Error>(piece), p))
    });
    Body::from_stream(stream)
}

async fn handle(
    State(shared): State<Arc<Shared>>,
    Extension(conn): Extension<ConnId>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let url = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    let path = parts.uri.path().to_string();
    let range = parts
        .headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    shared.log.lock().unwrap().push(RequestLog {
        method: parts.method.to_string(),
        path: path.clone(),
        url,
        range: range.clone(),
        headers: parts.headers.clone(),
        connection_id: conn.0,
    });

    if parts.method == Method::POST {
        let handler = shared.handlers.lock().unwrap().get(&path).cloned();
        if let Some(handler) = handler {
            let bytes = axum::body::to_bytes(body, usize::MAX)
                .await
                .unwrap_or_default();
            let answer = handler(&String::from_utf8_lossy(&bytes));
            let mut res = Response::new(Body::from(answer.data));
            *res.status_mut() =
                StatusCode::from_u16(answer.status.unwrap_or(200)).unwrap_or(StatusCode::OK);
            set_header(
                &mut res,
                header::CONTENT_TYPE,
                answer.content_type.as_deref().unwrap_or("application/json"),
            );
            return res;
        }
    }

    let entry = shared.files.lock().unwrap().get(&path).cloned();
    let Some(entry) = entry else {
        return plain(404);
    };
    let spec = &entry.spec;
    if let Some(delay) = spec.delay {
        tokio::time::sleep(delay).await;
    }
    if let Some(target) = &spec.redirect_to {
        let mut res = plain(302);
        set_header(&mut res, header::LOCATION, target);
        return res;
    }
    if let Some(status) = spec.status {
        return plain(status);
    }
    if let Some((count, status)) = spec.refuse_first
        && entry.asked.fetch_add(1, Ordering::SeqCst) < count
    {
        return plain(status);
    }

    let total = entry.data.len() as u64;
    if let Some((count, status)) = spec.refuse_extra_connections
        && entry.active.load(Ordering::SeqCst) >= count
        && range.as_deref() != Some("bytes=0-0")
    {
        shared.refused.fetch_add(1, Ordering::SeqCst);
        if status == 200 {
            let mut res = Response::new(Body::from(entry.data.as_ref().clone()));
            set_header(&mut res, header::CONTENT_LENGTH, &total.to_string());
            return res;
        }
        return plain(status);
    }

    let mut start = 0u64;
    let mut end = total.saturating_sub(1);
    let mut status = 200u16;
    let honour =
        spec.ranges && (!spec.ranges_only_for_probe || range.as_deref() == Some("bytes=0-0"));
    if honour && let Some((from, to)) = range.as_deref().and_then(parse_range) {
        if from >= total {
            let mut res = plain(416);
            set_header(&mut res, header::CONTENT_RANGE, &format!("bytes */{total}"));
            return res;
        }
        start = from;
        end = to.map_or(total - 1, |t| t.min(total - 1));
        status = 206;
        if let Some(shift) = spec.shift_range_start
            && range.as_deref() != Some("bytes=0-0")
        {
            start = (start + shift).min(end);
        }
    }

    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::from_u16(status).unwrap();
    set_header(
        &mut res,
        header::CONTENT_TYPE,
        spec.content_type
            .as_deref()
            .unwrap_or("application/octet-stream"),
    );
    if spec.ranges {
        set_header(&mut res, header::ACCEPT_RANGES, "bytes");
    }
    if status == 206 {
        set_header(
            &mut res,
            header::CONTENT_RANGE,
            &format!("bytes {start}-{end}/{total}"),
        );
    }
    let body_len = if total == 0 { 0 } else { end - start + 1 };
    if !spec.omit_length {
        set_header(&mut res, header::CONTENT_LENGTH, &body_len.to_string());
    }
    if let Some(v) = &spec.content_disposition {
        set_header(&mut res, header::CONTENT_DISPOSITION, v);
    }
    if let Some(v) = &spec.etag {
        set_header(&mut res, header::ETAG, v);
    }
    if let Some(v) = &spec.last_modified {
        set_header(&mut res, header::LAST_MODIFIED, v);
    }
    for (name, value) in &spec.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.as_str()),
            HeaderValue::from_str(value),
        ) {
            res.headers_mut().append(name, value);
        }
    }
    if body_len == 0 {
        return res;
    }

    let index = entry.served.fetch_add(1, Ordering::SeqCst);
    let drop_at = spec.drop_after.filter(|_| index < spec.drop_count);
    let rate = match &spec.throttle_by_range_start {
        Some(f) => Some(f(start)),
        None => spec.throttle_bytes_per_sec,
    }
    .filter(|r| *r > 0);
    let chunk = rate.map_or(64 * 1024, |r| (r / 20).max(16 * 1024));
    *res.body_mut() = body_stream(Pump {
        shared: shared.clone(),
        data: entry.data.clone(),
        pos: start,
        end,
        sent: 0,
        drop_at,
        rate,
        chunk,
        guard: Some(ActiveGuard::new(shared, entry)),
        sleep_first: None,
        failed: false,
    });
    res
}
