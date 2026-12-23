//! Port of `apps/desktop/test/engine/fragments.test.ts`, plus wrong-key, per-key and pause checks.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeEncrypt, KeyIvInit};
use serde_json::Map;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::fragments::{
    ByteRange, Fragment, FragmentKey, FragmentPlan, FragmentRunOptions, download_fragments,
    headers_for, sequence_iv,
};
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::model::FragProgress;
use turbodl_testkit::{FileSpec, TestServer};

const KIB: usize = 1024;

struct Env {
    server: TestServer,
    dir: TempDir,
}

impl Env {
    async fn new() -> Self {
        Env {
            server: TestServer::start().await,
            dir: tempfile::Builder::new()
                .prefix("turbodl-frag-")
                .tempdir()
                .unwrap(),
        }
    }

    fn out_path(&self) -> PathBuf {
        self.dir.path().join("out.bin")
    }

    fn out(&self) -> Vec<u8> {
        std::fs::read(self.out_path()).unwrap()
    }

    /// The options every test starts from (TS `run`): 3 connections, 10 ms retry base, 5 s idle timeout.
    fn options(
        &self,
        plan: FragmentPlan,
        progress: &Arc<Mutex<FragProgress>>,
    ) -> FragmentRunOptions {
        FragmentRunOptions {
            retry_base: Duration::from_millis(10),
            idle_timeout: Duration::from_secs(5),
            ..FragmentRunOptions::new(
                HttpClient::new(),
                self.out_path(),
                plan,
                progress.clone(),
                CancellationToken::new(),
                Arc::new(|| 3),
            )
        }
    }

    async fn run(
        &self,
        plan: FragmentPlan,
        progress: &Arc<Mutex<FragProgress>>,
    ) -> Result<(), EngineError> {
        download_fragments(self.options(plan, progress)).await
    }

    fn serve(&self, path: &str, data: &[u8], throttle: Option<usize>) {
        self.server.set_file(
            path,
            FileSpec {
                throttle_bytes_per_sec: throttle.map(|t| t as u64),
                ..FileSpec::new(data.to_vec())
            },
        );
    }

    /// `count` random parts at `/p<i>.ts`. With `slow_first` the first takes half a second and the others a fifth:
    /// long enough to overlap on a busy machine too.
    fn serve_parts(&self, count: usize, size: usize, slow_first: bool) -> Vec<Vec<u8>> {
        let parts: Vec<Vec<u8>> = (0..count)
            .map(|i| random_bytes(size, 100 + i as u64))
            .collect();
        for (i, data) in parts.iter().enumerate() {
            let throttle = slow_first.then_some(if i == 0 { 200 * KIB } else { 400 * KIB });
            self.serve(&format!("/p{i}.ts"), data, throttle);
        }
        parts
    }

    fn plan_of(&self, count: usize) -> FragmentPlan {
        FragmentPlan {
            init: None,
            fragments: (0..count)
                .map(|i| Fragment::new(self.server.url(&format!("/p{i}.ts")), i as u64))
                .collect(),
        }
    }

    fn hits(&self, path: &str) -> usize {
        self.server
            .requests()
            .iter()
            .filter(|r| r.path == path)
            .count()
    }
}

fn progress(count: u64, init_done: bool, done: u64, bytes: u64) -> FragProgress {
    FragProgress {
        count,
        init_done,
        done,
        bytes,
        extra: Map::new(),
    }
}

fn fresh() -> Arc<Mutex<FragProgress>> {
    Arc::new(Mutex::new(progress(0, false, 0, 0)))
}

fn snapshot(p: &Arc<Mutex<FragProgress>>) -> FragProgress {
    p.lock().unwrap().clone()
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

fn key16(seed: u64) -> [u8; 16] {
    random_bytes(16, seed).try_into().unwrap()
}

/// AES-128-CBC with PKCS#7 padding (TS `createCipheriv("aes-128-cbc", ...)`).
fn encrypt(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let mut buf = vec![0u8; (data.len() / 16 + 1) * 16];
    buf[..data.len()].copy_from_slice(data);
    let len = cbc::Encryptor::<Aes128>::new(key.into(), iv.into())
        .encrypt_padded::<Pkcs7>(&mut buf, data.len())
        .unwrap()
        .len();
    buf.truncate(len);
    buf
}

fn keyed(url: String, sequence: u64, key_url: String, iv: Option<[u8; 16]>) -> Fragment {
    Fragment {
        key: Some(FragmentKey { url: key_url, iv }),
        ..Fragment::new(url, sequence)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn appends_fragments_in_order_even_when_a_later_one_finishes_first() {
    let env = Env::new().await;
    let parts = env.serve_parts(6, 100 * KIB, true);
    let p = fresh();
    env.run(env.plan_of(6), &p).await.unwrap();
    assert!(env.out() == parts.concat());
    assert_eq!(snapshot(&p), progress(6, false, 6, 600 * KIB as u64));
    assert!(env.server.max_concurrent() >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_the_init_fragment_first() {
    let env = Env::new().await;
    let parts = env.serve_parts(2, 100 * KIB, false);
    let init = random_bytes(1000, 7);
    env.serve("/init.mp4", &init, None);
    let p = fresh();
    let plan = FragmentPlan {
        init: Some(Fragment::new(env.server.url("/init.mp4"), 0)),
        fragments: env.plan_of(2).fragments,
    };
    env.run(plan, &p).await.unwrap();
    assert!(env.out() == [init, parts.concat()].concat());
    assert!(snapshot(&p).init_done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetches_byte_ranges_of_one_file() {
    let env = Env::new().await;
    let whole = random_bytes(300 * KIB, 9);
    env.serve("/main.mp4", &whole, None);
    let url = env.server.url("/main.mp4");
    let ranged = |start: u64, end: u64, sequence: u64| Fragment {
        range: Some(ByteRange { start, end }),
        ..Fragment::new(url.clone(), sequence)
    };
    let plan = FragmentPlan {
        init: Some(ranged(0, 999, 0)),
        fragments: vec![
            ranged(1000, 149_999, 1),
            ranged(150_000, whole.len() as u64 - 1, 2),
        ],
    };
    env.run(plan, &fresh()).await.unwrap();
    assert!(env.out() == whole);
    let ranges: Vec<Option<String>> = env.server.requests().into_iter().map(|r| r.range).collect();
    assert!(
        ranges.contains(&Some("bytes=1000-149999".into())),
        "{ranges:?}"
    );
}

#[test]
fn sequence_iv_is_the_sequence_number_in_the_last_8_bytes() {
    let mut expected = [0u8; 16];
    expected[15] = 41;
    assert_eq!(sequence_iv(41), expected);
    let iv = sequence_iv(0x0102_0304_0506_0708);
    assert_eq!(iv[..8], [0; 8]);
    assert_eq!(iv[8..], [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decrypts_aes_128_fragments_with_an_explicit_iv_and_with_the_sequence_number_iv() {
    let env = Env::new().await;
    let key = key16(1);
    let iv = key16(2);
    env.serve("/key.bin", &key, None);
    let clear = [random_bytes(5000, 3), random_bytes(7000, 4)];
    env.serve("/e0.ts", &encrypt(&clear[0], &key, &iv), None);
    env.serve("/e1.ts", &encrypt(&clear[1], &key, &sequence_iv(41)), None);
    let key_url = env.server.url("/key.bin");
    let plan = FragmentPlan {
        init: None,
        fragments: vec![
            keyed(env.server.url("/e0.ts"), 40, key_url.clone(), Some(iv)),
            keyed(env.server.url("/e1.ts"), 41, key_url, None),
        ],
    };
    env.run(plan, &fresh()).await.unwrap();
    assert!(env.out() == clear.concat());
    assert_eq!(env.hits("/key.bin"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uses_each_fragments_own_key_and_fetches_every_key_once() {
    let env = Env::new().await;
    let (key_a, key_b) = (key16(11), key16(12));
    env.serve("/a.key", &key_a, None);
    env.serve("/b.key", &key_b, None);
    let clear: Vec<Vec<u8>> = (0..6)
        .map(|i| random_bytes(4000 + i * 16, 20 + i as u64))
        .collect();
    let mut fragments = Vec::new();
    for (i, data) in clear.iter().enumerate() {
        let (key, key_path) = if i < 3 {
            (&key_a, "/a.key")
        } else {
            (&key_b, "/b.key")
        };
        let sequence = 100 + i as u64;
        env.serve(
            &format!("/k{i}.ts"),
            &encrypt(data, key, &sequence_iv(sequence)),
            None,
        );
        fragments.push(keyed(
            env.server.url(&format!("/k{i}.ts")),
            sequence,
            env.server.url(key_path),
            None,
        ));
    }
    env.run(
        FragmentPlan {
            init: None,
            fragments,
        },
        &fresh(),
    )
    .await
    .unwrap();
    assert!(env.out() == clear.concat());
    assert_eq!(env.hits("/a.key"), 1);
    assert_eq!(env.hits("/b.key"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fails_with_the_ts_message_when_the_key_is_wrong() {
    let env = Env::new().await;
    let key = [0x42u8; 16];
    let iv = [0x24u8; 16];
    let clear = vec![0x5au8; 5000];
    env.serve("/e0.ts", &encrypt(&clear, &key, &iv), None);
    env.serve("/wrong.key", &[0x43u8; 16], None);
    let plan = FragmentPlan {
        init: None,
        fragments: vec![keyed(
            env.server.url("/e0.ts"),
            0,
            env.server.url("/wrong.key"),
            Some(iv),
        )],
    };
    let err = env.run(plan, &fresh()).await.unwrap_err();
    assert_eq!(err.describe(), "Could not decrypt a stream segment.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fails_with_the_ts_message_when_the_key_is_not_16_bytes() {
    let env = Env::new().await;
    env.serve("/e0.ts", &[0u8; 32], None);
    env.serve("/short.key", &[0x43u8; 15], None);
    let plan = FragmentPlan {
        init: None,
        fragments: vec![keyed(
            env.server.url("/e0.ts"),
            0,
            env.server.url("/short.key"),
            None,
        )],
    };
    let err = env.run(plan, &fresh()).await.unwrap_err();
    assert_eq!(err.describe(), "The stream's encryption key is invalid.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retries_a_dropped_fragment() {
    let env = Env::new().await;
    let data = random_bytes(200 * KIB, 5);
    env.server.set_file(
        "/drop.ts",
        FileSpec {
            drop_after: Some(50 * KIB as u64),
            drop_count: 2,
            ..FileSpec::new(data.clone())
        },
    );
    let plan = FragmentPlan {
        init: None,
        fragments: vec![Fragment::new(env.server.url("/drop.ts"), 0)],
    };
    env.run(plan, &fresh()).await.unwrap();
    assert!(env.out() == data);
    assert_eq!(env.hits("/drop.ts"), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fails_with_a_readable_message_when_a_fragment_is_gone() {
    let env = Env::new().await;
    env.serve_parts(1, 100 * KIB, false);
    let plan = FragmentPlan {
        init: None,
        fragments: vec![
            Fragment::new(env.server.url("/p0.ts"), 0),
            Fragment::new(env.server.url("/missing.ts"), 1),
        ],
    };
    let err = env.run(plan, &fresh()).await.unwrap_err();
    assert!(err.describe().contains("404"), "{err}");
    // a 404 is not retried
    assert_eq!(env.hits("/missing.ts"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_after_a_pause_without_fetching_appended_fragments_again() {
    let env = Env::new().await;
    let parts: Vec<Vec<u8>> = (0..8).map(|i| random_bytes(100 * KIB, 200 + i)).collect();
    for (i, data) in parts.iter().enumerate() {
        env.serve(&format!("/s{i}.ts"), data, Some(400 * KIB));
    }
    let plan = FragmentPlan {
        init: None,
        fragments: (0..parts.len())
            .map(|i| Fragment::new(env.server.url(&format!("/s{i}.ts")), i as u64))
            .collect(),
    };
    let p = fresh();
    let cancel = CancellationToken::new();
    let first = tokio::spawn(download_fragments(FragmentRunOptions {
        cancel: cancel.clone(),
        connections: Arc::new(|| 2),
        ..env.options(plan.clone(), &p)
    }));
    tokio::time::timeout(Duration::from_secs(20), async {
        while snapshot(&p).done < 2 && !first.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("two fragments appended");
    cancel.cancel();
    let err = first.await.unwrap().unwrap_err();
    assert!(matches!(err, EngineError::Aborted), "{err:?}");

    // what progress says is on disk is on disk
    let paused = snapshot(&p);
    let on_disk = env.out();
    assert!(on_disk.len() as u64 >= paused.bytes);
    let appended = parts[..paused.done as usize].concat();
    assert_eq!(paused.bytes, appended.len() as u64);
    assert!(on_disk[..appended.len()] == appended[..]);
    assert!(paused.done < 8, "paused after the end");

    // junk past the appended fragments (and past the final length) is cut off on resume
    let mut longer = on_disk[..appended.len()].to_vec();
    longer.resize(900 * KIB, 0xee);
    std::fs::write(env.out_path(), &longer).unwrap();

    download_fragments(FragmentRunOptions {
        connections: Arc::new(|| 2),
        ..env.options(plan, &p)
    })
    .await
    .unwrap();
    assert!(env.out() == parts.concat());
    assert_eq!(snapshot(&p), progress(8, false, 8, 800 * KIB as u64));
    for i in 0..paused.done {
        assert_eq!(
            env.hits(&format!("/s{i}.ts")),
            1,
            "fragment {i} fetched again"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_before_the_start_fails_as_aborted() {
    let env = Env::new().await;
    env.serve_parts(2, 10 * KIB, false);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = download_fragments(FragmentRunOptions {
        cancel,
        ..env.options(env.plan_of(2), &fresh())
    })
    .await
    .unwrap_err();
    assert!(matches!(err, EngineError::Aborted), "{err:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starts_over_when_the_plan_has_a_different_number_of_fragments() {
    let env = Env::new().await;
    let parts = env.serve_parts(3, 100 * KIB, false);
    let mut stale = progress(5, false, 2, 1234);
    stale.extra.insert("kept".into(), serde_json::json!(true));
    let p = Arc::new(Mutex::new(stale));
    env.run(env.plan_of(3), &p).await.unwrap();
    assert!(env.out() == parts.concat());
    let after = snapshot(&p);
    assert_eq!((after.count, after.done), (3, 3));
    assert_eq!(after.extra.get("kept"), Some(&serde_json::json!(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_runs_more_than_the_connection_limit_at_once() {
    let env = Env::new().await;
    let parts: Vec<Vec<u8>> = (0..20).map(|i| random_bytes(20 * KIB, 300 + i)).collect();
    for (i, data) in parts.iter().enumerate() {
        let throttle = if i == 0 { 20 } else { 400 } * KIB;
        env.serve(&format!("/w{i}.ts"), data, Some(throttle));
    }
    let plan = FragmentPlan {
        init: None,
        fragments: (0..parts.len())
            .map(|i| Fragment::new(env.server.url(&format!("/w{i}.ts")), i as u64))
            .collect(),
    };
    env.run(plan, &fresh()).await.unwrap();
    assert!(env.out() == parts.concat());
    assert!(
        env.server.max_concurrent() <= 3,
        "{}",
        env.server.max_concurrent()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sends_the_cookie_header_only_to_the_playlists_host() {
    let env = Env::new().await;
    env.serve_parts(1, 100 * KIB, false);
    let same = env.server.url("/p0.ts");
    let other = same.replace("127.0.0.1", "localhost");
    let plan = FragmentPlan {
        init: None,
        fragments: vec![Fragment::new(same, 0), Fragment::new(other, 1)],
    };
    let mut headers = Headers::new();
    headers.insert("Cookie".into(), "s=1".into());
    headers.insert("Referer".into(), "https://site.example/".into());
    let p = fresh();
    download_fragments(FragmentRunOptions {
        headers,
        cookie_host: Some("127.0.0.1".into()),
        ..env.options(plan, &p)
    })
    .await
    .unwrap();
    let hits: Vec<_> = env
        .server
        .requests()
        .into_iter()
        .filter(|r| r.path == "/p0.ts")
        .collect();
    let host = |r: &&turbodl_testkit::RequestLog, prefix: &str| {
        r.header("host").is_some_and(|h| h.starts_with(prefix))
    };
    let same = hits.iter().find(|r| host(r, "127.0.0.1")).unwrap();
    let cross = hits.iter().find(|r| host(r, "localhost")).unwrap();
    assert_eq!(same.header("cookie"), Some("s=1"));
    assert_eq!(cross.header("cookie"), None);
    assert_eq!(cross.header("referer"), Some("https://site.example/"));

    let mut only_cookie = Headers::new();
    only_cookie.insert("Cookie".into(), "a".into());
    assert_eq!(
        headers_for(&only_cookie, "https://x.example/", None),
        only_cookie
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaves_an_empty_file_for_an_empty_plan() {
    let env = Env::new().await;
    env.run(FragmentPlan::default(), &fresh()).await.unwrap();
    assert!(env.out_path().exists());
    assert!(env.out().is_empty());
}
