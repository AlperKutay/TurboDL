//! A public Instagram profile read signed out through the app's own path: `AppCore` over the browser platform (the
//! installed Chrome or Edge, a fresh temporary profile under a temp data folder, the session in memory only, never
//! the keyring), its first posts listed, one post's media picked and downloaded by TurboDL's own HTTP engine.
//!
//! The live check talks to the real Instagram, so it runs only when `TURBODL_LIVE=1`:
//! `TURBODL_LIVE=1 cargo test -p turbodl-app --test instagram_live -- --nocapture --test-threads=1`
//! `TURBODL_LIVE_IG_PROFILE` names the profile (default `instagram`). It loads ONE profile page and ONE post page,
//! never signs in and never retries: Instagram's login wall or slow-down fails it with a note saying so. Afterwards no
//! browser profile and no browser of its own may be left.
//!
//! The same steps also run, always, against the demo seen signed out (no browser, no network but a local test
//! server), so the live check's own steps stay in working order between live runs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::platform::{
    BrowserPlatform, BrowserPlatformOptions, InstagramPlatform,
};
use turbodl_app::instagram::view::InstagramFindResult;
use turbodl_app::instagram_browser::profiles_root;
use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::profile_service::ProfileResult;
use turbodl_core::instagram::saved::SavedPost;
use turbodl_core::instagram::saved_service::SavedPageResult;
use turbodl_core::manager::Mode;
use turbodl_core::model::DownloadStatus;
use turbodl_testkit::{FileSpec, TestServer};

fn live() -> bool {
    std::env::var("TURBODL_LIVE").as_deref() == Ok("1")
}

/// The app over `platform`, everything in `root`: data folder, download folder, Documents, the bridge on a free port.
async fn start(root: &Path, platform: Arc<dyn InstagramPlatform>) -> (Arc<AppCore>, Events) {
    let data = root.join("user");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("settings.json"),
        json!({ "baseDir": root.join("dl").to_string_lossy() }).to_string(),
    )
    .unwrap();
    let core = AppCore::start(
        AppPaths {
            data_dir: data,
            downloads_dir: root.join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            version: "0.0.1".into(),
            opener: Arc::new(NoOpener),
            save_debounce: Duration::from_millis(50),
            documents_dir: Some(root.join("Documents")),
            extension_dir: Some(root.join("extension-src")),
            instagram: platform,
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    let events = core.subscribe();
    (core, events)
}

/// What one run found and downloaded.
#[derive(Debug)]
struct Found {
    full_name: String,
    posts: usize,
    code: String,
    items: usize,
    kind: InstagramMediaKind,
    file: PathBuf,
    size: u64,
    magic: &'static str,
}

/// What a downloaded file is, by its first bytes.
fn magic(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpeg")
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("webp")
    } else if head.len() >= 8 && &head[4..8] == b"ftyp" {
        Some("mp4/heic (ftyp)")
    } else {
        None
    }
}

/// The post to download: a photo when the page lists one, else a carousel (likely to hold a photo), else the first.
fn pick(posts: &[SavedPost]) -> Option<&SavedPost> {
    let usable: Vec<&SavedPost> = posts
        .iter()
        .filter(|p| p.code.as_deref().is_some_and(|c| !c.is_empty()) && p.sign_in_only.is_none())
        .collect();
    [Some(1), Some(8)]
        .iter()
        .find_map(|kind| usable.iter().find(|p| p.media_type == *kind).copied())
        .or_else(|| usable.first().copied())
}

async fn within<T>(
    limit: Duration,
    what: &str,
    step: impl Future<Output = T>,
) -> Result<T, String> {
    tokio::time::timeout(limit, step)
        .await
        .map_err(|_| format!("{what} took longer than {limit:?}"))
}

/// The steps: the profile loads as signed-out visitors see it, its first page of posts is listed, one post is read
/// from its own page and one of its items (a photo when there is one) is downloaded. One try each, no retries.
async fn one_post(
    core: &Arc<AppCore>,
    events: &mut Events,
    username: &str,
) -> Result<Found, String> {
    let state = core.snapshot().instagram;
    if state.signed_in || !state.memory_only {
        return Err(format!(
            "expected signed out with the session in memory only, got {state:?}"
        ));
    }
    let loaded = within(
        Duration::from_secs(180),
        "the profile load",
        core.profile_load(username),
    )
    .await?;
    let (profile, limited) = match loaded {
        ProfileResult::Profile {
            profile, limited, ..
        } => (profile, limited),
        ProfileResult::RateLimited => {
            return Err("Instagram asked to slow down (its login wall or rate limit) on the profile page; not retried".into());
        }
        ProfileResult::SignedOut => {
            return Err("Instagram sent the profile page to its sign-in page; not retried".into());
        }
        ProfileResult::Failed { message } => {
            return Err(format!("the profile didn't load: {message}"));
        }
    };
    if !profile.username.eq_ignore_ascii_case(username) || limited != Some(true) {
        return Err(format!(
            "expected @{username} as signed-out visitors see it, got @{} (limited: {limited:?})",
            profile.username
        ));
    }
    let page = match within(
        Duration::from_secs(60),
        "the first page of posts",
        core.profile_page(username, None),
    )
    .await?
    {
        SavedPageResult::Page { page } => page,
        other => return Err(format!("the posts weren't listed: {other:?}")),
    };
    let post = pick(&page.posts)
        .ok_or_else(|| format!("no post with a code among the {} listed", page.posts.len()))?;
    let code = post.code.clone().unwrap_or_default();
    // the post's own page is read here (signed out, in the shared read slot and the account's pace)
    within(
        Duration::from_secs(180),
        "reading the post's page",
        core.open_profile_picks(username, vec![post.id.clone()]),
    )
    .await?
    .map_err(|message| format!("post {code} couldn't be read: {message}"))?;
    let pending = within(Duration::from_secs(10), "the picker", async {
        loop {
            match events.recv().await {
                Some(CoreEvent::PendingOpened(id)) => return Some(id),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await?
    .ok_or("the events ended before the picker opened")?;
    // the items the pick came with: no page is loaded again
    let items = match core.find_instagram(&pending).await {
        InstagramFindResult::Items { items } => items,
        other => return Err(format!("the picker holds no items: {other:?}")),
    };
    let index = items
        .iter()
        .position(|i| i.kind == InstagramMediaKind::Image)
        .unwrap_or(0);
    let kind = items.get(index).ok_or("the post showed no items")?.kind;
    // one item only: no indices would download every one
    core.confirm_instagram(&pending, vec![index], Mode::Now)
        .await
        .map_err(|message| format!("the download wasn't added: {message}"))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let record = loop {
        let downloads = core.snapshot().downloads;
        if let Some(view) = downloads.iter().find(|d| {
            matches!(
                d.record.status,
                DownloadStatus::Completed | DownloadStatus::Error
            )
        }) {
            break view.record.clone();
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the download didn't end within 120 s: {downloads:?}"
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    if record.status != DownloadStatus::Completed {
        return Err(format!(
            "the download failed: {}",
            record.error.unwrap_or_default()
        ));
    }
    let file = Path::new(&record.dir).join(&record.filename);
    let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let magic = magic(&bytes[..bytes.len().min(16)]).ok_or_else(|| {
        format!(
            "{} isn't a picture or video: starts with {:02x?}",
            file.display(),
            &bytes[..bytes.len().min(16)]
        )
    })?;
    Ok(Found {
        full_name: profile.full_name,
        posts: page.posts.len(),
        code,
        items: items.len(),
        kind,
        size: bytes.len() as u64,
        file,
        magic,
    })
}

/// How many processes have `dir` on their command line (a browser started with a profile in it).
fn processes_running_from(dir: &Path) -> Vec<String> {
    let needle = dir.to_string_lossy().to_string();
    #[cfg(windows)]
    let listed = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_Process | ForEach-Object { $_.CommandLine }",
        ])
        .output();
    #[cfg(unix)]
    let listed = std::process::Command::new("ps")
        .args(["-ww", "-eo", "args"])
        .output();
    let listed = String::from_utf8_lossy(&listed.expect("process list").stdout).to_string();
    listed
        .lines()
        .filter(|l| l.contains(&needle))
        .map(str::to_string)
        .collect()
}

fn profiles_left(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

async fn wait_for(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    ready()
}

/// No browser profile is left in `dir` and no browser of ours runs from it (Edge's identity_helper.exe, started
/// outside the browser's process tree, may take a while longer to end on its own).
async fn clean(dir: &Path) -> Result<(), String> {
    if !wait_for(Duration::from_secs(20), || profiles_left(dir).is_empty()).await {
        return Err(format!(
            "browser profiles left in {}: {:?}",
            dir.display(),
            profiles_left(dir)
        ));
    }
    let browsers = || {
        processes_running_from(dir)
            .into_iter()
            .filter(|l| !l.to_lowercase().contains("identity_helper.exe"))
            .collect::<Vec<_>>()
    };
    if !wait_for(Duration::from_secs(10), || browsers().is_empty()).await {
        return Err(format!(
            "a browser still runs from {}: {:?}",
            dir.display(),
            browsers()
        ));
    }
    if !wait_for(Duration::from_secs(40), || {
        processes_running_from(dir).is_empty()
    })
    .await
    {
        return Err(format!(
            "a helper still runs from {}: {:?}",
            dir.display(),
            processes_running_from(dir)
        ));
    }
    Ok(())
}

/// Runs the steps, then closes the profile and quits the app whatever they found, then checks what is left.
async fn run(root: &Path, platform: Arc<dyn InstagramPlatform>, username: &str) -> Found {
    let (core, mut events) = start(root, platform).await;
    let found = one_post(&core, &mut events, username).await;
    core.close_profile(username).await;
    tokio::time::timeout(Duration::from_secs(60), core.shutdown())
        .await
        .expect("the quit hung")
        .unwrap();
    let left = clean(&profiles_root(&root.join("user"))).await;
    eprintln!("found: {found:#?}");
    eprintln!("left behind: {left:?}");
    let found = found.unwrap_or_else(|why| panic!("{why}"));
    left.unwrap_or_else(|why| panic!("{why}"));
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn live_a_public_profile_loads_signed_out_and_one_posts_media_downloads() {
    if !live() {
        eprintln!("skipped: TURBODL_LIVE != 1");
        return;
    }
    let username = std::env::var("TURBODL_LIVE_IG_PROFILE")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "instagram".into());
    let root = tempfile::tempdir().unwrap();
    // the app's own platform with a temp data folder: its browsers' profiles go under it, no keyring
    let platform = Arc::new(BrowserPlatform::new(BrowserPlatformOptions {
        data_dir: root.path().join("user"),
        keyring: false,
        test_site: None,
        reports_dir: None,
    }));
    let found = run(root.path(), platform, &username).await;
    assert!(found.posts > 0 && !found.code.is_empty());
    assert!(found.size > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_checks_steps_read_the_demo_seen_signed_out() {
    let server = TestServer::start().await;
    for n in 0..10u8 {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend([n; 100]);
        server.set_file(
            &format!("/ig/{n}.png"),
            FileSpec {
                content_type: Some("image/png".into()),
                ..FileSpec::new(png)
            },
        );
    }
    let root = tempfile::tempdir().unwrap();
    let base = server.url("");
    let platform = Arc::new(DemoPlatform::new(base.trim_end_matches('/'), true));
    let found = run(root.path(), platform, "demo.public").await;
    // demo.public's first page: a carousel, a video and DP3, its photo
    assert_eq!(found.posts, 3);
    assert_eq!(found.code, "DP3");
    assert_eq!(found.kind, InstagramMediaKind::Image);
    assert_eq!(found.magic, "png");
    assert_eq!(found.size, 108);
    assert!(
        found
            .file
            .starts_with(root.path().join("dl").join("Instagram").join("demo.public"))
    );
    assert_eq!(found.full_name, "Demo Public");
    assert!(found.items >= 1);
}
