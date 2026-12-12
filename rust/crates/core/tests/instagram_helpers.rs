//! The small helpers around the Instagram parsers (TS `agent`, `folders`, `files`, `item-download`, `partition`,
//! `pacer` and `reports` tests, and the cases their code has that no TS test names).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::future::join3;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::agent::{Agent, chrome_agent};
use turbodl_core::instagram::files::instagram_extension;
use turbodl_core::instagram::folders::{
    ItemPlace, account_folder, highlights_folder, instagram_folder, item_folder, tagged_folder,
};
use turbodl_core::instagram::item_download::{ItemTarget, item_download};
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::pacer::{
    AsksToSlowDown, FailedPage, InstagramPacer, PaceClock, SLOW_DOWN, failed_page, failure_text,
};
use turbodl_core::instagram::partition::{
    blocked_frame, is_instagram_address, is_instagram_script_host, signed_in_now,
};
use turbodl_core::instagram::reports::ReportWriter;
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind};
use turbodl_core::model::{Category, DownloadKind};

fn item(kind: InstagramMediaKind, url: &str) -> InstagramItem {
    InstagramItem {
        kind,
        url: url.to_string(),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: None,
        shared: None,
        owner: None,
    }
}

// agent

#[test]
fn chrome_agent_drops_electrons_and_the_apps_own_tokens_leaving_chromes() {
    let electron = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) @turbodl/desktop/0.4.0 Chrome/146.0.7680.65 Electron/44.7.0 Safari/537.36";
    assert_eq!(
        chrome_agent(electron),
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.7680.65 Safari/537.36"
    );
    let named = chrome_agent(&electron.replace("@turbodl/desktop", "TurboDL"));
    assert!(!named.contains("TurboDL") && !named.contains("Electron"));
    // case does not matter, and the spaces left behind are one
    assert_eq!(chrome_agent("A  turbodl/1 B   ELECTRON/2  C "), "A B C");
}

#[test]
fn chrome_agent_leaves_a_plain_chrome_agent_as_it_is() {
    let chrome = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";
    assert_eq!(chrome_agent(chrome), chrome);
}

// folders

fn base() -> PathBuf {
    PathBuf::from("base")
}

#[test]
fn puts_a_profiles_tagged_posts_beside_its_folder_when_downloads_arent_kept_per_account() {
    assert_eq!(
        tagged_folder(&base(), "a", false),
        base().join("Instagram").join("a · Tagged")
    );
}

#[test]
fn puts_a_profiles_tagged_posts_under_its_folder_when_downloads_are_kept_per_account() {
    assert_eq!(
        tagged_folder(&base(), "a", true),
        base().join("Instagram").join("a").join("Tagged")
    );
}

#[test]
fn keeps_highlights_and_tagged_posts_apart() {
    for by_account in [true, false] {
        assert_ne!(
            tagged_folder(&base(), "a", by_account),
            highlights_folder(&base(), "a", by_account)
        );
    }
}

#[test]
fn lays_out_accounts_highlights_and_the_instagram_folder() {
    assert_eq!(instagram_folder(&base()), base().join("Instagram"));
    assert_eq!(
        account_folder(&base(), "who/ever:"),
        base().join("Instagram").join("who_ever_")
    );
    assert_eq!(
        highlights_folder(&base(), "a", true),
        base().join("Instagram").join("a").join("Highlights")
    );
    assert_eq!(
        highlights_folder(&base(), "a", false),
        base().join("Instagram").join("a · Highlights")
    );
}

#[test]
fn sends_an_item_to_its_accounts_folder_only_when_kept_per_account_and_the_owner_is_known() {
    let mut owned = item(InstagramMediaKind::Image, "https://c/1.jpg");
    owned.owner = Some("someone".to_string());
    let place = |by_account, highlight| ItemPlace {
        base_dir: Path::new("base"),
        by_account,
        highlight,
    };
    let default = Path::new("default");
    assert_eq!(
        item_folder(default, &owned, &place(true, false)),
        base().join("Instagram").join("someone")
    );
    assert_eq!(
        item_folder(default, &owned, &place(true, true)),
        base().join("Instagram").join("someone").join("Highlights")
    );
    assert_eq!(item_folder(default, &owned, &place(false, false)), default);
    let nameless = item(InstagramMediaKind::Image, "https://c/1.jpg");
    assert_eq!(
        item_folder(default, &nameless, &place(true, false)),
        default
    );
    owned.owner = Some(String::new());
    assert_eq!(item_folder(default, &owned, &place(true, false)), default);
}

// files

#[test]
fn takes_the_extension_from_the_address_by_kind() {
    let ext = |kind, url: &str| instagram_extension(&item(kind, url));
    use InstagramMediaKind::{Image, Video};
    assert_eq!(ext(Image, "https://c/a/1.JPG?x=1.mp4"), "jpg");
    assert_eq!(ext(Image, "https://c/a/1.webp"), "webp");
    assert_eq!(ext(Image, "https://c/a/1.heic"), "heic");
    assert_eq!(ext(Image, "https://c/a/1.gif"), "jpg");
    assert_eq!(ext(Image, "https://c/a/1"), "jpg");
    assert_eq!(ext(Video, "https://c/a/1.mov"), "mov");
    assert_eq!(ext(Video, "https://c/a/1.MP4"), "mp4");
    assert_eq!(ext(Video, "https://c/a/1.webm"), "mp4");
    assert_eq!(ext(Video, "not an address"), "mp4");
}

// item download

fn target() -> ItemTarget {
    ItemTarget {
        default_dir: PathBuf::from("default"),
        base_dir: PathBuf::from("base"),
        by_account: true,
        highlight: false,
        fallback: "post".to_string(),
        page_url: "https://www.instagram.com/p/C1/".to_string(),
        agent: "Chrome/1".to_string(),
    }
}

#[test]
fn turns_a_picked_item_into_a_download_in_its_accounts_folder_with_the_cdns_headers() {
    let mut photo = item(InstagramMediaKind::Image, "https://c/a/9.jpg?sig=1");
    photo.media_id = Some("3400000000000000009".to_string());
    photo.owner = Some("someone".to_string());
    let d = item_download(&photo, 0, &target());
    assert_eq!(d.kind, DownloadKind::Http);
    assert_eq!(d.url, "https://c/a/9.jpg?sig=1");
    assert_eq!(
        d.page_url.as_deref(),
        Some("https://www.instagram.com/p/C1/")
    );
    assert_eq!(d.filename, "3400000000000000009.jpg");
    assert_eq!(
        PathBuf::from(&d.dir),
        base().join("Instagram").join("someone")
    );
    assert_eq!(d.category, Category::Images);
    assert_eq!((d.size, d.resumable), (None, true));
    assert_eq!(
        d.headers,
        BTreeMap::from([
            (
                "Referer".to_string(),
                "https://www.instagram.com/".to_string()
            ),
            ("User-Agent".to_string(), "Chrome/1".to_string()),
        ])
    );
    assert!(d.ytdlp.is_none() && d.stream.is_none());
}

#[test]
fn names_an_item_without_an_id_by_the_fallback_and_its_place_and_sends_no_agent_when_there_is_none()
{
    let clip = item(InstagramMediaKind::Video, "https://c/a/v.mov");
    let mut t = target();
    t.agent = String::new();
    t.by_account = false;
    let d = item_download(&clip, 2, &t);
    assert_eq!(d.filename, "post-3.mov");
    assert_eq!(PathBuf::from(&d.dir), PathBuf::from("default"));
    assert_eq!(d.category, Category::Video);
    assert_eq!(
        d.headers.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["Referer"]
    );
}

#[test]
fn sanitizes_the_file_name() {
    let mut odd = item(InstagramMediaKind::Image, "https://c/a/1.jpg");
    odd.media_id = Some("a/b".to_string());
    assert_eq!(item_download(&odd, 0, &target()).filename, "a_b.jpg");
}

// partition

#[test]
fn loads_pages_and_frames_from_instagram_only_images_and_scripts_from_anywhere() {
    assert!(!blocked_frame(
        "mainFrame",
        "https://www.instagram.com/p/C1/"
    ));
    assert!(!blocked_frame(
        "mainFrame",
        "https://l.instagram.com/?u=https%3A%2F%2Fevil.example"
    ));
    assert!(blocked_frame("mainFrame", "https://evil.example/login"));
    assert!(blocked_frame("subFrame", "https://evil.example/frame"));
    assert!(blocked_frame("mainFrame", "http://www.instagram.com/"));
    assert!(!blocked_frame(
        "image",
        "https://scontent.cdninstagram.com/a.jpg"
    ));
    assert!(is_instagram_address("https://instagram.com/"));
    assert!(!is_instagram_address("https://notinstagram.com/"));
    assert!(!is_instagram_address("not an address"));
}

#[test]
fn knows_instagrams_script_hosts_its_cdns_over_https() {
    assert!(is_instagram_script_host(
        "https://static.cdninstagram.com/rsrc.php/v4/yX/r/abc.js"
    ));
    assert!(is_instagram_script_host(
        "https://scontent-ams2-1.cdninstagram.com/a.js"
    ));
    assert!(!is_instagram_script_host(
        "http://static.cdninstagram.com/a.js"
    ));
    assert!(!is_instagram_script_host("https://www.instagram.com/a.js"));
    assert!(!is_instagram_script_host(
        "https://evilcdninstagram.com/a.js"
    ));
    assert!(!is_instagram_script_host(
        "https://static.cdninstagram.com.evil.example/a.js"
    ));
    assert!(!is_instagram_script_host("not an address"));
}

#[test]
fn counts_a_sign_in_done_only_once_a_new_session_arrives_or_the_page_leaves_sign_in_and_check_pages()
 {
    // an old session sitting in the browser while Instagram asks for a check
    assert!(!signed_in_now(
        Some("old"),
        Some("old"),
        "https://www.instagram.com/challenge/abc/"
    ));
    assert!(!signed_in_now(
        Some("old"),
        Some("old"),
        "https://www.instagram.com/accounts/login/"
    ));
    assert!(signed_in_now(
        Some("old"),
        Some("new"),
        "https://www.instagram.com/challenge/abc/"
    ));
    assert!(signed_in_now(
        None,
        Some("s"),
        "https://www.instagram.com/accounts/login/"
    ));
    assert!(signed_in_now(
        Some("old"),
        Some("old"),
        "https://www.instagram.com/"
    ));
    assert!(!signed_in_now(None, None, "https://www.instagram.com/"));
    // an empty session is none, and an address that isn't one never ends an old session's check
    assert!(!signed_in_now(None, Some(""), "https://www.instagram.com/"));
    assert!(!signed_in_now(Some("old"), Some("old"), "not an address"));
}

// pacer

/// A clock that only moves when it waits.
#[derive(Default)]
struct FakeClock {
    now: Mutex<u64>,
    waits: Mutex<Vec<u64>>,
}

impl FakeClock {
    fn advance(&self, ms: u64) {
        *self.now.lock().unwrap() += ms;
    }

    fn waits(&self) -> Vec<u64> {
        self.waits.lock().unwrap().clone()
    }
}

#[async_trait]
impl PaceClock for FakeClock {
    fn now(&self) -> u64 {
        *self.now.lock().unwrap()
    }

    async fn wait(&self, ms: u64, _cancel: Option<&CancellationToken>) {
        self.waits.lock().unwrap().push(ms);
        self.advance(ms);
    }
}

fn pacer() -> (InstagramPacer, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::default());
    (InstagramPacer::new(clock.clone()), clock)
}

/// An error that is not Instagram's: it never holds the pacer.
struct Offline;

impl AsksToSlowDown for Offline {
    fn asks_to_slow_down(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn gives_every_request_its_own_slot_1_5_s_after_the_one_before() {
    let (p, clock) = pacer();
    join3(p.pace(None), p.pace(None), p.pace(None)).await;
    assert_eq!(clock.waits(), vec![1500, 1500]);
}

#[tokio::test]
async fn takes_a_fresh_slot_now_when_the_last_one_has_passed() {
    let (p, clock) = pacer();
    p.pace(None).await;
    clock.advance(5000);
    p.pace(None).await;
    assert_eq!(clock.waits(), Vec::<u64>::new());
}

#[tokio::test]
async fn holds_every_request_for_2_minutes_after_instagram_asks_to_slow_down() {
    let (p, clock) = pacer();
    let asked = p
        .ask(async { Err::<(), _>(SavedError::new(SavedErrorKind::RateLimited)) })
        .await;
    assert!(asked.is_err());
    assert!(p.held());
    clock.advance(2 * 60_000 - 1);
    assert!(p.held());
    clock.advance(1);
    assert!(!p.held());
}

#[test]
fn holds_every_request_for_2_minutes_when_told_to_as_a_slow_down_does() {
    let (p, clock) = pacer();
    p.hold();
    assert!(p.held());
    clock.advance(2 * 60_000);
    assert!(!p.held());
}

#[tokio::test]
async fn doesnt_hold_after_other_failures() {
    let (p, _) = pacer();
    assert!(
        p.ask(async { Err::<(), _>(SavedError::http(500)) })
            .await
            .is_err()
    );
    assert!(p.ask(async { Err::<(), _>(Offline) }).await.is_err());
    assert!(!p.held());
    assert_eq!(p.ask(async { Ok::<_, Offline>(7) }).await.ok(), Some(7));
}

#[tokio::test]
async fn holds_for_a_slow_down_a_client_answers_boxed_and_not_for_its_other_errors() {
    type ClientError = Box<dyn std::error::Error + Send + Sync>;
    let (p, _) = pacer();
    let other: Result<(), ClientError> = p.ask(async { Err("offline".into()) }).await;
    assert!(other.is_err());
    let http: Result<(), ClientError> = p
        .ask(async { Err(Box::new(SavedError::http(500)) as ClientError) })
        .await;
    assert!(http.is_err());
    assert!(!p.held());
    let limited: Result<(), ClientError> = p
        .ask(async { Err(Box::new(SavedError::new(SavedErrorKind::RateLimited)) as ClientError) })
        .await;
    assert!(limited.is_err());
    assert!(p.held());
}

#[tokio::test(start_paused = true)]
async fn paces_on_tokios_clock_and_stops_waiting_when_cancelled() {
    let p = InstagramPacer::system();
    let start = tokio::time::Instant::now();
    join3(p.pace(None), p.pace(None), p.pace(None)).await;
    assert_eq!(start.elapsed().as_millis(), 3000);
    // a cancelled wait comes back at once, the slot stays taken
    let token = CancellationToken::new();
    token.cancel();
    let before = tokio::time::Instant::now();
    p.pace(Some(&token)).await;
    assert_eq!(before.elapsed().as_millis(), 0);
    // the cancelled pace still took its slot (4.5 s): the next one waits behind it, 3 s from now instead of 1.5 s
    let again = tokio::time::Instant::now();
    p.pace(None).await;
    assert_eq!(again.elapsed().as_millis(), 3000);
}

#[test]
fn says_what_failed_for_a_grid() {
    let saved = |kind| failed_page(&SavedError::new(kind));
    assert_eq!(saved(SavedErrorKind::SignedOut), FailedPage::SignedOut);
    assert_eq!(saved(SavedErrorKind::RateLimited), FailedPage::RateLimited);
    assert_eq!(
        saved(SavedErrorKind::BadAnswer),
        FailedPage::Failed {
            message: "Instagram's answer couldn't be read.".to_string()
        }
    );
    assert_eq!(
        failure_text(&SavedError::http(500)),
        "Instagram answered HTTP 500."
    );
    let other = std::io::Error::other("offline");
    assert_eq!(
        failed_page(&other),
        FailedPage::Failed {
            message: "offline".to_string()
        }
    );
    assert_eq!(
        serde_json::to_string(&FailedPage::RateLimited).unwrap(),
        r#"{"type":"rateLimited"}"#
    );
    assert_eq!(
        SLOW_DOWN,
        "Instagram asked TurboDL to slow down. Try again in a few minutes."
    );
}

// reports

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn writes_what_the_page_held_to_folder_time_suffix_making_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("instagram-reports");
    ReportWriter::new(&folder, "-tagged.json")
        .now(|| 1_790_000_000_000)
        .write(
            "https://www.instagram.com/someone/tagged/",
            &[r#"{"a":1}"#.to_string(), "{}".to_string()],
        );
    assert_eq!(names(&folder), vec!["1790000000000-tagged.json"]);
    assert_eq!(
        fs::read_to_string(folder.join("1790000000000-tagged.json")).unwrap(),
        r#"{"url":"https://www.instagram.com/someone/tagged/","documents":["{\"a\":1}","{}"]}"#
    );
}

#[test]
fn keeps_only_the_newest_five_of_its_own_reports_and_leaves_other_files_alone() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("5-instagram.json"), "{}").unwrap();
    fs::write(dir.path().join("notes.txt"), "kept").unwrap();
    let time = Arc::new(Mutex::new(1u64));
    let clock = time.clone();
    let writer = ReportWriter::new(dir.path(), "-tagged.json").now(move || {
        let mut t = clock.lock().unwrap();
        *t += 1;
        *t - 1
    });
    for _ in 0..7 {
        writer.write("https://www.instagram.com/someone/tagged/", &[]);
    }
    // a time with more digits still counts as newer
    *time.lock().unwrap() = 10;
    writer.write("https://www.instagram.com/someone/tagged/", &[]);
    assert_eq!(
        names(dir.path()),
        vec![
            "10-tagged.json",
            "4-tagged.json",
            "5-instagram.json",
            "5-tagged.json",
            "6-tagged.json",
            "7-tagged.json",
            "notes.txt"
        ]
    );
}

#[test]
fn never_fails_when_the_report_cant_be_written() {
    let dir = tempfile::tempdir().unwrap();
    // a file where the folder should be
    let blocked = dir.path().join("taken");
    fs::write(&blocked, "").unwrap();
    let told = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = told.clone();
    ReportWriter::new(&blocked, "-tagged.json")
        .warn(move |message, _| sink.lock().unwrap().push(message.to_string()))
        .write("https://www.instagram.com/someone/tagged/", &[]);
    assert_eq!(
        *told.lock().unwrap(),
        vec!["Could not write the Instagram report:".to_string()]
    );
}

/// The app's agent is the browser's, asked once when first needed (never at start: that would start a browser).
#[tokio::test]
async fn an_agent_is_resolved_once_when_first_needed_and_tried_again_after_a_failure() {
    use futures_util::FutureExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = Arc::new(AtomicUsize::new(0));
    let agent = Agent::resolved_by(Arc::new({
        let asked = asked.clone();
        move || {
            let n = asked.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Err("no browser".to_string())
                } else {
                    Ok("Browser/9".to_string())
                }
            }
            .boxed()
        }
    }));
    assert_eq!(agent.known(), "");
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    // none to be had: none is sent, and the next use asks again
    assert_eq!(agent.get().await, "");
    assert_eq!(agent.get().await, "Browser/9");
    assert_eq!(agent.clone().get().await, "Browser/9");
    assert_eq!(agent.known(), "Browser/9");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    let fixed: Agent = "TestAgent/1".into();
    assert_eq!(fixed.known(), "TestAgent/1");
    assert_eq!(fixed.get().await, "TestAgent/1");
    assert_eq!(Agent::default().get().await, "");
}

/// A page the browser ran told its agent already: a backup's CDN fetches (whose headers can't wait) see it, and
/// nobody asks the browser again.
#[tokio::test]
async fn an_agent_a_browser_page_already_told_is_known_without_asking() {
    use futures_util::FutureExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let seen: Arc<Mutex<Option<String>>> = Arc::default();
    let asked = Arc::new(AtomicUsize::new(0));
    let agent = Agent::from_browser(
        Arc::new({
            let asked = asked.clone();
            move || {
                asked.fetch_add(1, Ordering::SeqCst);
                async { Ok("Asked/1".to_string()) }.boxed()
            }
        }),
        Arc::new({
            let seen = seen.clone();
            move || seen.lock().unwrap().clone()
        }),
    );
    assert_eq!(agent.known(), "");
    *seen.lock().unwrap() = Some("Seen/2".into());
    assert_eq!(agent.known(), "Seen/2");
    assert_eq!(agent.get().await, "Seen/2");
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}
