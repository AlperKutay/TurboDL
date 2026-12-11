//! Port of `apps/desktop/test/engine/download-task.test.ts`, plus the pause-mid-split check.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use turbodl_core::consts::{MIB, TEMP_SUFFIX};
use turbodl_core::engine::http::{EngineError, HttpClient};
use turbodl_core::engine::segments::{segments_valid, total_received};
use turbodl_core::engine::task::{
    HttpDownloadTask, HttpTaskOptions, TaskHandle, is_fatal, is_limit_error,
};
use turbodl_core::model::{Category, DownloadKind, DownloadRecord, DownloadStatus};
use turbodl_testkit::{FileSpec, TestServer};

const KIB: usize = 1024;
const MB: usize = MIB as usize;

struct Env {
    server: TestServer,
    dir: TempDir,
}

impl Env {
    async fn new() -> Self {
        Env {
            server: TestServer::start().await,
            dir: tempfile::Builder::new()
                .prefix("turbodl-task-")
                .tempdir()
                .unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn record(&self, url_path: &str, filename: &str) -> DownloadRecord {
        self.record_in(url_path, filename, self.dir.path())
    }

    fn record_in(&self, url_path: &str, filename: &str, dir: &Path) -> DownloadRecord {
        DownloadRecord {
            id: "t1".into(),
            kind: DownloadKind::Http,
            url: self.server.url(url_path),
            page_url: None,
            filename: filename.into(),
            dir: dir.to_string_lossy().into_owned(),
            category: Category::Other,
            size: None,
            received: 0,
            status: DownloadStatus::Queued,
            error: None,
            headers: BTreeMap::new(),
            resumable: false,
            etag: None,
            last_modified: None,
            segments: Vec::new(),
            ytdlp: None,
            stream: None,
            via_scheduler: false,
            created_at: now_ms(),
            completed_at: None,
            extra: Default::default(),
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Deterministic pseudo-random bytes (xorshift64*), different per `seed`.
fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        out.extend_from_slice(&state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out.truncate(len);
    out
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn options(connections: usize) -> HttpTaskOptions {
    HttpTaskOptions {
        retry_base: Duration::from_millis(10),
        idle_timeout: Duration::from_secs(5),
        ..HttpTaskOptions::new(Arc::new(move || connections))
    }
}

fn task(record: DownloadRecord, opts: HttpTaskOptions) -> Arc<HttpDownloadTask> {
    Arc::new(HttpDownloadTask::new(record, opts, HttpClient::new()))
}

/// Runs a task to its end and returns the final record.
async fn run(record: DownloadRecord, opts: HttpTaskOptions) -> DownloadRecord {
    let t = task(record, opts);
    t.clone().start().await;
    t.record()
}

/// Starts a task, pauses it after `after` and returns the paused record.
async fn run_then_pause(
    record: DownloadRecord,
    opts: HttpTaskOptions,
    after: Duration,
) -> DownloadRecord {
    let t = task(record, opts);
    let running = tokio::spawn(t.clone().start());
    tokio::time::sleep(after).await;
    t.pause();
    running.await.unwrap();
    t.record()
}

fn throttled(data: &[u8], bytes_per_sec: usize) -> FileSpec {
    FileSpec {
        throttle_bytes_per_sec: Some(bytes_per_sec as u64),
        ..FileSpec::new(data.to_vec())
    }
}

/// The first segment fast, every other range start slow.
fn fast_first(data: &[u8], slow: usize) -> FileSpec {
    let slow = slow as u64;
    FileSpec {
        throttle_by_range_start: Some(Arc::new(
            move |start| {
                if start == 0 { 64 * MIB } else { slow }
            },
        )),
        ..FileSpec::new(data.to_vec())
    }
}

/// `(from, to)` of every ranged request but the probe.
fn ranges(server: &TestServer, skip: usize) -> Vec<(u64, u64)> {
    server.requests()[skip..]
        .iter()
        .filter_map(|r| r.range.clone())
        .filter(|r| r != "bytes=0-0")
        .map(|r| {
            let (from, to) = r.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            (from.parse().unwrap(), to.parse().unwrap())
        })
        .collect()
}

#[tokio::test]
async fn downloads_with_several_connections_and_produces_an_identical_file() {
    let env = Env::new().await;
    let data = random_bytes(4 * MB, 1);
    env.server.set_file("/f.bin", throttled(&data, 4 * MB));
    let rec = run(env.record("/f.bin", "f.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(rec.received, data.len() as u64);
    assert_eq!(sha(&std::fs::read(env.path("f.bin")).unwrap()), sha(&data));
    assert!(env.server.max_concurrent() >= 2);
    assert!(!env.path(&format!("f.bin{TEMP_SUFFIX}")).exists());
}

#[tokio::test]
async fn pauses_and_resumes_from_a_persisted_record_without_starting_over() {
    let env = Env::new().await;
    let data = random_bytes(8 * MB, 2);
    env.server.set_file("/big.bin", throttled(&data, MB));
    let paused = run_then_pause(
        env.record("/big.bin", "big.bin"),
        options(4),
        Duration::from_millis(800),
    )
    .await;
    assert_eq!(paused.status, DownloadStatus::Paused);
    assert!(paused.received > 0);
    assert!(paused.received < data.len() as u64);

    let restored = paused.clone();
    let sent_before = env.server.bytes_sent();
    let rec = run(restored, options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(
        sha(&std::fs::read(env.path("big.bin")).unwrap()),
        sha(&data)
    );
    assert!(env.server.bytes_sent() - sent_before < data.len() as u64);
}

#[tokio::test]
async fn restarts_cleanly_when_the_temp_file_vanished_between_sessions() {
    let env = Env::new().await;
    let data = random_bytes(6 * MB, 3);
    env.server.set_file("/v.bin", throttled(&data, MB));
    let paused = run_then_pause(
        env.record("/v.bin", "v.bin"),
        options(4),
        Duration::from_millis(600),
    )
    .await;
    std::fs::remove_file(env.path(&format!("v.bin{TEMP_SUFFIX}"))).unwrap();
    env.server.set_file("/v.bin", FileSpec::new(data.clone()));
    let rec = run(paused.clone(), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(sha(&std::fs::read(env.path("v.bin")).unwrap()), sha(&data));
}

#[tokio::test]
async fn retries_dropped_connections() {
    let env = Env::new().await;
    let data = random_bytes(3 * MB, 4);
    env.server.set_file(
        "/drop.bin",
        FileSpec {
            drop_after: Some(200 * KIB as u64),
            drop_count: 3,
            ..FileSpec::new(data.clone())
        },
    );
    let rec = run(env.record("/drop.bin", "drop.bin"), options(3)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(
        sha(&std::fs::read(env.path("drop.bin")).unwrap()),
        sha(&data)
    );
}

#[tokio::test]
async fn uses_a_single_connection_when_the_server_has_no_range_support() {
    let env = Env::new().await;
    let data = random_bytes(2 * MB, 5);
    env.server.set_file(
        "/nr.bin",
        FileSpec {
            ranges: false,
            ..FileSpec::new(data.clone())
        },
    );
    let rec = run(env.record("/nr.bin", "nr.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert!(!rec.resumable);
    assert!(env.server.requests()[1..].iter().all(|r| r.range.is_none()));
    assert_eq!(sha(&std::fs::read(env.path("nr.bin")).unwrap()), sha(&data));
}

#[tokio::test]
async fn falls_back_to_one_connection_when_ranges_only_work_for_the_probe() {
    let env = Env::new().await;
    let data = random_bytes(3 * MB, 6);
    env.server.set_file(
        "/liar.bin",
        FileSpec {
            ranges_only_for_probe: true,
            ..FileSpec::new(data.clone())
        },
    );
    let rec = run(env.record("/liar.bin", "liar.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert!(!rec.resumable);
    assert_eq!(
        sha(&std::fs::read(env.path("liar.bin")).unwrap()),
        sha(&data)
    );
}

/// Review Focus 5: a 206 whose `Content-Range` starts elsewhere than asked is not trusted.
#[tokio::test]
async fn falls_back_to_one_connection_when_a_range_answer_starts_elsewhere() {
    let env = Env::new().await;
    let data = random_bytes(3 * MB, 19);
    env.server.set_file(
        "/shifted.bin",
        FileSpec {
            shift_range_start: Some(1000),
            ..FileSpec::new(data.clone())
        },
    );
    let rec = run(env.record("/shifted.bin", "shifted.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert!(!rec.resumable);
    assert!(
        !ranges(&env.server, 0).is_empty(),
        "segments were asked for"
    );
    assert!(
        env.server.requests().last().unwrap().range.is_none(),
        "the file came from one request without a range"
    );
    assert_eq!(
        sha(&std::fs::read(env.path("shifted.bin")).unwrap()),
        sha(&data)
    );
}

#[tokio::test]
async fn splits_a_slow_segment_when_a_connection_becomes_free() {
    let env = Env::new().await;
    let data = random_bytes(8 * MB, 7);
    env.server.set_file("/split.bin", fast_first(&data, 2 * MB));
    let rec = run(env.record("/split.bin", "split.bin"), options(2)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(
        sha(&std::fs::read(env.path("split.bin")).unwrap()),
        sha(&data)
    );
    let starts: Vec<u64> = ranges(&env.server, 0).iter().map(|r| r.0).collect();
    assert!(starts.iter().any(|&s| s != 0 && s != 4 * MIB));
}

#[tokio::test]
async fn fails_with_a_readable_message_on_404() {
    let env = Env::new().await;
    env.server.set_status("/missing", 404);
    let rec = run(env.record("/missing", "missing.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert!(rec.error.unwrap().contains("404"));
}

#[tokio::test]
async fn starts_over_when_the_server_file_changed_etag() {
    let env = Env::new().await;
    let v1 = random_bytes(6 * MB, 8);
    let v2 = random_bytes(6 * MB, 9);
    env.server.set_file(
        "/e.bin",
        FileSpec {
            etag: Some("\"v1\"".into()),
            ..throttled(&v1, MB)
        },
    );
    let paused = run_then_pause(
        env.record("/e.bin", "e.bin"),
        options(4),
        Duration::from_millis(600),
    )
    .await;
    assert!(paused.received > 0);
    env.server.set_file(
        "/e.bin",
        FileSpec {
            etag: Some("\"v2\"".into()),
            ..FileSpec::new(v2.clone())
        },
    );
    let rec = run(paused.clone(), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(sha(&std::fs::read(env.path("e.bin")).unwrap()), sha(&v2));
}

#[tokio::test]
async fn picks_a_free_name_when_the_target_exists() {
    let env = Env::new().await;
    std::fs::write(env.path("dup.bin"), "old").unwrap();
    env.server
        .set_file("/dup.bin", FileSpec::new(random_bytes(1000, 10)));
    let rec = run(env.record("/dup.bin", "dup.bin"), options(4)).await;
    assert_eq!(rec.filename, "dup (1).bin");
    assert_eq!(std::fs::read_to_string(env.path("dup.bin")).unwrap(), "old");
}

#[tokio::test]
async fn downloads_files_of_unknown_size_and_empty_files() {
    let env = Env::new().await;
    let data = random_bytes(300 * KIB, 11);
    env.server.set_file(
        "/chunked",
        FileSpec {
            ranges: false,
            omit_length: true,
            ..FileSpec::new(data.clone())
        },
    );
    let rec = run(env.record("/chunked", "chunked.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(rec.size, Some(data.len() as u64));

    env.server.set_file("/empty", FileSpec::new(Vec::new()));
    let empty = run(env.record("/empty", "empty.bin"), options(4)).await;
    assert_eq!(empty.status, DownloadStatus::Completed);
    assert_eq!(std::fs::read(env.path("empty.bin")).unwrap().len(), 0);
}

/// The TS test uses a folder whose parent is a file (Windows will not let a test make a folder
/// unwritable without changing ACLs); that is "Could not create the download folder." here.
#[tokio::test]
async fn reports_an_unwritable_folder_as_an_error_instead_of_throwing() {
    let env = Env::new().await;
    let blocker = env.path("not-a-folder");
    std::fs::write(&blocker, "x").unwrap();
    env.server
        .set_file("/w.bin", FileSpec::new(random_bytes(1000, 12)));
    let rec = run(
        env.record_in("/w.bin", "w.bin", &blocker.join("sub")),
        options(4),
    )
    .await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert_eq!(
        rec.error.as_deref(),
        Some("Could not create the download folder.")
    );
}

#[test]
fn a_folder_without_write_permission_is_fatal_and_says_so() {
    let err = EngineError::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    assert!(is_fatal(&err));
    assert_eq!(err.describe(), "No permission to write to the folder.");
}

#[test]
fn classifies_fatal_and_limit_errors() {
    assert!(is_fatal(&EngineError::RangeNotSupported));
    assert!(is_fatal(&EngineError::Http(404)));
    assert!(is_fatal(&EngineError::Http(403)));
    assert!(!is_fatal(&EngineError::Http(408)));
    assert!(!is_fatal(&EngineError::Http(429)));
    assert!(!is_fatal(&EngineError::Http(503)));
    assert!(!is_fatal(&EngineError::network(
        "The connection was lost.",
        Some("ECONNRESET")
    )));
    assert!(!is_fatal(&EngineError::Aborted));
    assert!(is_fatal(&EngineError::Io(std::io::Error::from(
        std::io::ErrorKind::StorageFull
    ))));
    for status in [403, 429, 503] {
        assert!(is_limit_error(&EngineError::Http(status)));
    }
    assert!(is_limit_error(&EngineError::RangeNotSupported));
    assert!(!is_limit_error(&EngineError::Http(404)));
    assert!(!is_limit_error(&EngineError::Http(500)));
    assert!(!is_limit_error(&EngineError::Aborted));
}

#[tokio::test]
async fn asks_for_at_most_chunk_size_bytes_per_request_and_reuses_the_connection() {
    let env = Env::new().await;
    let data = random_bytes(2 * MB, 13);
    env.server
        .set_file("/chunks.bin", FileSpec::new(data.clone()));
    let opts = HttpTaskOptions {
        chunk_size: Some(256 * KIB as u64),
        ..options(1)
    };
    let rec = run(env.record("/chunks.bin", "chunks.bin"), opts).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(
        sha(&std::fs::read(env.path("chunks.bin")).unwrap()),
        sha(&data)
    );
    let asked = ranges(&env.server, 0);
    assert_eq!(asked.len(), 8);
    for (from, to) in asked {
        let len = to - from + 1;
        assert!(len <= 256 * KIB as u64);
    }
    // the probe's socket is closed; every chunk after that rides one kept-alive socket
    assert!(env.server.connections() <= 2);
}

#[tokio::test]
async fn keeps_chunking_while_a_slow_segment_is_split() {
    let env = Env::new().await;
    let data = random_bytes(6 * MB, 14);
    env.server
        .set_file("/chunk-split.bin", fast_first(&data, 2 * MB));
    let opts = HttpTaskOptions {
        chunk_size: Some(MIB),
        ..options(2)
    };
    let rec = run(env.record("/chunk-split.bin", "chunk-split.bin"), opts).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(
        sha(&std::fs::read(env.path("chunk-split.bin")).unwrap()),
        sha(&data)
    );
    for (from, to) in ranges(&env.server, 0) {
        let len = to - from + 1;
        assert!(len <= MIB);
    }
}

async fn carries_on_with_fewer_connections(status: u16) {
    let env = Env::new().await;
    let data = random_bytes(16 * MB, 15);
    env.server.set_file(
        "/cap.bin",
        FileSpec {
            refuse_extra_connections: Some((2, status)),
            ..throttled(&data, 4 * MB)
        },
    );
    let opts = HttpTaskOptions {
        retry_base: Duration::from_millis(200),
        ..options(8)
    };
    let rec = run(env.record("/cap.bin", "cap.bin"), opts).await;
    assert_eq!(rec.status, DownloadStatus::Completed, "status {status}");
    assert!(rec.resumable);
    assert_eq!(
        sha(&std::fs::read(env.path("cap.bin")).unwrap()),
        sha(&data)
    );
    assert!(env.server.max_concurrent() <= 2);
    // refused at the start (6 of 8), not retried into the cap again and again
    assert!(env.server.refused() <= 8);
}

#[tokio::test]
async fn carries_on_with_fewer_connections_when_the_server_refuses_extra_ones_with_403() {
    carries_on_with_fewer_connections(403).await;
}

#[tokio::test]
async fn carries_on_with_fewer_connections_when_the_server_refuses_extra_ones_with_429() {
    carries_on_with_fewer_connections(429).await;
}

#[tokio::test]
async fn carries_on_with_fewer_connections_when_the_server_refuses_extra_ones_with_503() {
    carries_on_with_fewer_connections(503).await;
}

#[tokio::test]
async fn carries_on_with_fewer_connections_when_the_server_refuses_extra_ones_with_200() {
    carries_on_with_fewer_connections(200).await;
}

#[tokio::test]
async fn still_fails_with_the_servers_error_when_every_connection_is_refused() {
    let env = Env::new().await;
    env.server.set_file(
        "/closed.bin",
        FileSpec {
            refuse_extra_connections: Some((0, 403)),
            ..FileSpec::new(random_bytes(4 * MB, 16))
        },
    );
    let rec = run(env.record("/closed.bin", "closed.bin"), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Error);
    assert!(rec.error.unwrap().contains("403"));
}

#[tokio::test]
async fn says_how_many_connections_the_server_allows_for_a_few_seconds() {
    let env = Env::new().await;
    env.server.set_file(
        "/note.bin",
        FileSpec {
            refuse_extra_connections: Some((2, 403)),
            ..throttled(&random_bytes(4 * MB, 17), 2 * MB)
        },
    );
    let t = task(env.record("/note.bin", "note.bin"), options(4));
    let running = tokio::spawn(t.clone().start());
    let mut seen = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        seen = t.note();
        if seen.is_some() {
            break;
        }
    }
    t.pause();
    running.await.unwrap();
    assert_eq!(
        seen.as_deref(),
        Some("The server allows at most 2 connections.")
    );
}

/// Review Focus 1. 16 MiB rather than 8 MiB: with 4 connections 8 MiB plans 2 MiB segments, and a
/// segment that has received a byte has less than `MIN_SPLIT_REMAINING` (2 MiB) left, so it could
/// never be split. With 4 MiB segments the fast first one finishes and the slow ones are split.
/// Multi-threaded so the workers really write while the pause lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_mid_split_resumes_to_identical_file() {
    let env = Env::new().await;
    let size = 16 * MB;
    let data = random_bytes(size, 18);
    env.server.set_file("/mid.bin", fast_first(&data, MB));
    let t = task(env.record("/mid.bin", "mid.bin"), options(4));
    let running = tokio::spawn(t.clone().start());
    let mut split = false;
    for _ in 0..1000 {
        if t.record().segments.len() > 4 {
            split = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // pause while the slow workers (and the new right half) are writing
    t.pause();
    running.await.unwrap();
    assert!(split, "no split was observed");

    let saved = t.record();
    assert_eq!(saved.status, DownloadStatus::Paused);
    assert!(saved.segments.len() > 4);
    assert!(segments_valid(&saved.segments, size as u64));
    assert_eq!(saved.received, total_received(&saved.segments));
    assert!(saved.received < size as u64);
    let temp = std::fs::read(env.path(&format!("mid.bin{TEMP_SUFFIX}"))).unwrap();
    assert_eq!(temp.len(), size);
    for s in &saved.segments {
        let (a, b) = (s.start as usize, (s.start + s.received) as usize);
        assert!(temp[a..b] == data[a..b], "finished bytes of {s:?} differ");
    }

    let before = env.server.requests().len();
    env.server.set_file("/mid.bin", throttled(&data, 8 * MB));
    let rec = run(saved.clone(), options(4)).await;
    assert_eq!(rec.status, DownloadStatus::Completed);
    assert_eq!(
        sha(&std::fs::read(env.path("mid.bin")).unwrap()),
        sha(&data)
    );
    for (from, to) in ranges(&env.server, before) {
        for s in saved.segments.iter().filter(|s| s.received > 0) {
            let done_to = s.start + s.received - 1;
            assert!(
                to < s.start || from > done_to,
                "bytes={from}-{to} asks again for finished bytes {}-{done_to}",
                s.start
            );
        }
    }
}
