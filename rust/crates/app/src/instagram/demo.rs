//! Instagram stood in for (TS `instagram/demo.ts`), for tests and end-to-end runs (`TURBODL_USER_DATA` with
//! `TURBODL_INSTAGRAM_DEMO_BASE`): every link is a post of three photos served at `<base>/ig/<n>.png`, signed in
//! already as demo.user (unless `TURBODL_INSTAGRAM_DEMO_SIGNED_OUT`), nothing kept on disk.
//!
//! Saved: All holds six posts on two pages (the first a carousel), "Trips" three; profiles demo.person (with two
//! highlights), demo.locked, demo.plain (no highlights, its second post a video), and two as signed-out visitors see
//! them, with or without the session: demo.public (seven posts on three pages; two highlights, the second on the
//! tray's next page) and demo.open (three posts on two pages, none hidden, no highlights). demo.public's DP5 answers
//! `SignInOnly` whatever the cookies are, as if Instagram showed it only to signed-in visitors. A profile's tagged
//! page shows its first two posts. Waits are short. The screens' pictures (covers, thumbnails) are made in memory, a
//! colour per `<n>`: only the backups' and downloads' fetches go to `<base>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, Headers};
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::backup::SourceError;
use turbodl_core::instagram::driver::SignInWindow;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::pacer::{PaceClock, SystemClock};
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_pages::{ProfilePages, ProfileSource};
use turbodl_core::instagram::saved::{
    SavedCollection, SavedError, SavedErrorKind, SavedPage, SavedPost,
};
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::CollectionsSource;
use turbodl_core::instagram::session::Crypt;
use turbodl_core::instagram::tagged_feed::TaggedSource;
use turbodl_core::model::BrowserCookie;
use url::Url;

use super::pictures::{PictureFetch, png_of};
use super::platform::{InstagramPlatform, MemoryCrypt};

/// The demo's session (TS `DEMO_COOKIE`).
pub fn demo_cookie() -> BrowserCookie {
    BrowserCookie {
        domain: ".instagram.com".into(),
        host_only: false,
        path: "/".into(),
        secure: true,
        expires: 0.0,
        name: "sessionid".into(),
        value: "demo".into(),
        http_only: None,
        same_site: None,
    }
}

/// demo.public's post that Instagram shows only to signed-in visitors.
const SIGN_IN_ONLY: &str = "DP5";
/// The highlight whose page asks to sign in.
const GONE_HIGHLIGHT: &str = "17900000000000099";

/// The profile seen signed out a post's code belongs to: demo.public's DP…, demo.open's DO….
fn signed_out_owner(code: &str) -> Option<&'static str> {
    if code.starts_with("DP") {
        Some("demo.public")
    } else if code.starts_with("DO") {
        Some("demo.open")
    } else {
        None
    }
}

/// One demo profile: its pages of posts, its tray and the tray's next page.
#[derive(Clone)]
struct DemoProfile {
    profile: InstagramProfile,
    pages: Vec<Vec<SavedPost>>,
    highlights: Vec<Highlight>,
    more_highlights: Option<Vec<Highlight>>,
    limited: bool,
}

struct Demo {
    base: String,
    profiles: HashMap<String, DemoProfile>,
}

impl Demo {
    fn png(&self, n: u32) -> String {
        format!("{}/ig/{n}.png", self.base)
    }

    fn image(&self, n: u32, media_id: String) -> InstagramItem {
        InstagramItem {
            kind: InstagramMediaKind::Image,
            url: self.png(n),
            width: None,
            height: None,
            duration: None,
            thumbnail: None,
            media_id: Some(media_id),
            shared: None,
            owner: None,
        }
    }

    /// A saved feed's post as Instagram's REST answer holds it.
    fn photo(&self, pk: &str, n: u32) -> Value {
        json!({
            "pk": pk,
            "code": format!("D{pk}"),
            "image_versions2": { "candidates": [{ "url": self.png(n), "width": 640, "height": 640 }] },
        })
    }

    fn feed(&self, posts: Vec<Value>, next: Option<&str>) -> String {
        let mut answer = json!({
            "items": posts.into_iter().map(|media| json!({ "media": media })).collect::<Vec<_>>(),
            "more_available": next.is_some(),
            "status": "ok",
        });
        if let Some(next) = next {
            answer["next_max_id"] = json!(next);
        }
        answer.to_string()
    }

    fn all(&self, page: usize) -> String {
        if page == 0 {
            let mut first = self.photo("d1", 0);
            first["carousel_media"] = json!([self.photo("d1a", 0), self.photo("d1b", 1)]);
            self.feed(
                vec![first, self.photo("d2", 1), self.photo("d3", 2)],
                Some("page2"),
            )
        } else {
            self.feed(
                vec![
                    self.photo("d4", 0),
                    self.photo("d5", 1),
                    self.photo("d6", 2),
                ],
                None,
            )
        }
    }

    fn trips(&self) -> String {
        self.feed(
            vec![
                self.photo("t1", 2),
                self.photo("t2", 1),
                self.photo("t3", 0),
            ],
            None,
        )
    }
}

fn profile(
    id: &str,
    username: &str,
    full_name: &str,
    is_private: bool,
    following: bool,
    post_count: Option<i64>,
) -> InstagramProfile {
    InstagramProfile {
        id: id.into(),
        username: username.into(),
        full_name: full_name.into(),
        is_private,
        following,
        picture: None,
        post_count,
    }
}

fn highlight(id: &str, title: &str, cover: String) -> Highlight {
    Highlight {
        id: id.into(),
        title: title.into(),
        cover: Some(cover),
    }
}

fn demo_profiles(base: &str) -> HashMap<String, DemoProfile> {
    let png = |n: u32| format!("{base}/ig/{n}.png");
    let post = |k: u32, kind: InstagramMediaKind| SavedPost {
        id: format!("p{k}"),
        cover: Some(png(k % 3)),
        items: vec![InstagramItem {
            kind,
            url: png(k % 3),
            width: None,
            height: None,
            duration: None,
            thumbnail: None,
            media_id: Some(format!("p{k}")),
            shared: None,
            owner: None,
        }],
        pinned: (k == 1).then_some(true),
        ..bare_post()
    };
    let photo = |k: u32| post(k, InstagramMediaKind::Image);
    // a video post: a photo file served as its video (saved with .mp4, as a video is)
    let video = |k: u32| post(k, InstagramMediaKind::Video);
    let cover = |code: &str, media_type: i64| SavedPost {
        id: format!("{code}-post"),
        code: Some(code.into()),
        cover: Some(png(0)),
        items: Vec::new(),
        unread: Some(true),
        media_type: Some(media_type),
        ..bare_post()
    };
    let none = || Vec::new();
    let mut profiles = HashMap::new();
    let mut add = |p: DemoProfile| {
        profiles.insert(p.profile.username.clone(), p);
    };
    add(DemoProfile {
        profile: profile(
            "5100000000000000007",
            "demo.person",
            "Demo Person",
            false,
            true,
            Some(6),
        ),
        pages: vec![
            vec![photo(1), photo(2), photo(3)],
            vec![photo(4), photo(5), photo(6)],
        ],
        highlights: vec![
            highlight("17900000000000002", "Summer", png(1)),
            highlight("17900000000000003", "Winter", png(2)),
        ],
        more_highlights: None,
        limited: false,
    });
    add(DemoProfile {
        profile: profile(
            "5100000000000000010",
            "demo.expired",
            "Demo Expired",
            false,
            true,
            Some(1),
        ),
        pages: vec![vec![photo(1)]],
        highlights: vec![highlight(GONE_HIGHLIGHT, "Gone", png(0))],
        more_highlights: None,
        limited: false,
    });
    // seen signed out: covers only, each read from its own page; Instagram doesn't say how many posts it holds
    add(DemoProfile {
        profile: profile(
            "5100000000000000011",
            "demo.public",
            "Demo Public",
            false,
            false,
            None,
        ),
        pages: vec![
            vec![cover("DP1", 8), cover("DP2", 2), cover("DP3", 1)],
            vec![cover("DP4", 1), cover(SIGN_IN_ONLY, 1), cover("DP6", 8)],
            vec![cover("DP7", 1)],
        ],
        highlights: vec![highlight("17900000000000005", "Trips", png(1))],
        more_highlights: Some(vec![highlight("17900000000000006", "Food", png(2))]),
        limited: true,
    });
    // seen signed out too, every post shown to signed-out visitors
    add(DemoProfile {
        profile: profile(
            "5100000000000000012",
            "demo.open",
            "Demo Open",
            false,
            false,
            None,
        ),
        pages: vec![
            vec![cover("DO1", 1), cover("DO2", 8)],
            vec![cover("DO3", 1)],
        ],
        highlights: none(),
        more_highlights: None,
        limited: true,
    });
    // no highlights; its second post is a video
    add(DemoProfile {
        profile: profile(
            "5100000000000000009",
            "demo.plain",
            "Demo Plain",
            false,
            true,
            Some(3),
        ),
        pages: vec![vec![photo(1), video(2), photo(3)]],
        highlights: none(),
        more_highlights: None,
        limited: false,
    });
    add(DemoProfile {
        profile: profile(
            "5100000000000000008",
            "demo.locked",
            "Demo Locked",
            true,
            false,
            Some(4),
        ),
        pages: vec![Vec::new()],
        highlights: none(),
        more_highlights: None,
        limited: false,
    });
    profiles
}

/// A post with nothing but what each demo post sets.
fn bare_post() -> SavedPost {
    SavedPost {
        id: String::new(),
        code: None,
        cover: None,
        items: Vec::new(),
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

fn bad_answer() -> SavedError {
    SavedError::new(SavedErrorKind::BadAnswer)
}

/// A demo profile's page: the tray as read so far, and its one next page until it is read (a signed-out tray), as
/// `ProfileFeed` keeps them.
struct DemoProfilePage {
    found: Option<DemoProfile>,
    tray: Mutex<(Vec<Highlight>, Option<String>)>,
}

#[async_trait]
impl ProfileSource for DemoProfilePage {
    async fn profile(&self) -> Result<InstagramProfile, SourceError> {
        match &self.found {
            Some(found) => Ok(found.profile.clone()),
            None => Err(Box::new(bad_answer())),
        }
    }

    fn highlights(&self) -> Vec<Highlight> {
        self.tray
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    fn limited(&self) -> bool {
        self.found.as_ref().is_some_and(|f| f.limited)
    }

    fn tray_cursor(&self) -> Option<String> {
        self.tray
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    async fn page(
        &self,
        cursor: Option<&str>,
        _cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SourceError> {
        let k: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
        let pages = self
            .found
            .as_ref()
            .map(|f| f.pages.as_slice())
            .unwrap_or(&[]);
        Ok(SavedPage {
            posts: pages.get(k).cloned().unwrap_or_default(),
            next: (k + 1 < pages.len()).then(|| (k + 1).to_string()),
        })
    }

    async fn more_highlights(
        &self,
        _cancel: Option<&CancellationToken>,
    ) -> Result<Option<Vec<Highlight>>, SourceError> {
        let mut tray = self.tray.lock().unwrap_or_else(|e| e.into_inner());
        let more = tray.1.take().map(|_| {
            self.found
                .as_ref()
                .and_then(|f| f.more_highlights.clone())
                .unwrap_or_default()
        });
        if let Some(more) = &more {
            tray.0.extend(more.iter().cloned());
        }
        Ok(more)
    }

    fn close(&self) {}
}

/// A demo profile's tagged page: its first two posts, as if other accounts had tagged it in them (one known only by
/// its cover is shown with that picture: a tagged backup reads no post's own page).
struct DemoTaggedPage {
    found: bool,
    posts: Vec<SavedPost>,
}

#[async_trait]
impl TaggedSource for DemoTaggedPage {
    async fn load(&self) -> Result<(), SourceError> {
        if self.found {
            Ok(())
        } else {
            Err(Box::new(bad_answer()))
        }
    }

    async fn page(
        &self,
        _cursor: Option<&str>,
        _cancel: Option<&CancellationToken>,
    ) -> Result<SavedPage, SavedError> {
        Ok(SavedPage {
            posts: self.posts.clone(),
            next: None,
        })
    }

    fn close(&self) {}
}

#[async_trait]
impl ProfilePages for Demo {
    fn open(&self, username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn ProfileSource> {
        let found = self.profiles.get(username).cloned();
        let tray = match &found {
            Some(f) => (
                f.highlights.clone(),
                f.more_highlights.as_ref().map(|_| "tray2".to_string()),
            ),
            None => (Vec::new(), None),
        };
        Arc::new(DemoProfilePage {
            found,
            tray: Mutex::new(tray),
        })
    }

    fn open_tagged(&self, username: &str, _cookies: Vec<BrowserCookie>) -> Arc<dyn TaggedSource> {
        let found = self.profiles.get(username);
        let posts = found
            .map(|f| f.pages.concat())
            .unwrap_or_default()
            .into_iter()
            .take(2)
            .map(|p| {
                if p.items.is_empty() {
                    SavedPost {
                        cover: Some(self.png(0)),
                        items: vec![self.image(0, format!("{}-tagged", p.id))],
                        id: p.id,
                        ..bare_post()
                    }
                } else {
                    p
                }
            })
            .collect();
        Arc::new(DemoTaggedPage {
            found: found.is_some(),
            posts,
        })
    }

    /// A highlight's two stories, named after it; the signed-out profiles' posts (DP…, DO…) two photos of that
    /// account; any other link three photos.
    async fn find(
        &self,
        link: &InstagramLink,
        _cookies: Vec<BrowserCookie>,
        _cancel: Option<&CancellationToken>,
    ) -> FindOutcome {
        match link {
            InstagramLink::Highlight { id } if id == GONE_HIGHLIGHT => {
                return FindOutcome::SignedOut { at: None };
            }
            InstagramLink::Post { code } if code == SIGN_IN_ONLY => return FindOutcome::SignInOnly,
            _ => {}
        }
        let shown = |n: u32, media_id: String, owner: Option<&str>| InstagramItem {
            thumbnail: Some(self.png(n)),
            owner: owner.map(str::to_string),
            ..self.image(n, media_id)
        };
        let items = match link {
            InstagramLink::Post { code } if signed_out_owner(code).is_some() => [1, 2]
                .into_iter()
                .map(|n| shown(n, format!("{code}-{n}"), signed_out_owner(code)))
                .collect(),
            InstagramLink::Highlight { id } => [1, 2]
                .into_iter()
                .map(|n| shown(n, format!("h{id}-{n}"), None))
                .collect(),
            _ => [0, 1, 2]
                .into_iter()
                .map(|n| InstagramItem {
                    width: Some(64),
                    height: Some(64),
                    ..shown(n, format!("demo{n}"), None)
                })
                .collect(),
        };
        FindOutcome::Items {
            items,
            details: None,
        }
    }
}

#[async_trait]
impl HttpGet for Demo {
    async fn get(
        &self,
        url: &str,
        _headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        let u = Url::parse(url).map_err(|e| EngineError::Other(e.to_string()))?;
        let body = if u.path().ends_with("/web_form_data/") {
            json!({ "form_data": { "username": "demo.user" }, "status": "ok" }).to_string()
        } else if u.path().contains("/feed/collection/") {
            self.trips()
        } else if u.query_pairs().any(|(k, v)| k == "max_id" && v == "page2") {
            self.all(1)
        } else {
            self.all(0)
        };
        Ok(HttpAnswer { status: 200, body })
    }
}

#[async_trait]
impl CollectionsSource for Demo {
    async fn collections(
        &self,
        _username: &str,
        _cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        Ok(Some(vec![
            SavedCollection {
                id: "demo-all".into(),
                name: "All posts".into(),
                count: Some(6),
                cover: None,
                is_all: true,
            },
            SavedCollection {
                id: "demo-trips".into(),
                name: "Trips".into(),
                count: Some(3),
                cover: None,
                is_all: false,
            },
        ]))
    }
}

#[async_trait]
impl SignInWindow for Demo {
    async fn sign_in(
        &self,
        _at: Option<&str>,
        _cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String> {
        Ok(Some(vec![demo_cookie()]))
    }
}

/// Real time, short waits (at most 20 ms).
struct ShortWaits(SystemClock);

#[async_trait]
impl PaceClock for ShortWaits {
    fn now(&self) -> u64 {
        self.0.now()
    }

    async fn wait(&self, ms: u64, cancel: Option<&CancellationToken>) {
        self.0.wait(ms.min(20), cancel).await;
    }
}

/// A colour per demo picture.
const COLOURS: [[u8; 3]; 6] = [
    [232, 93, 117],
    [86, 140, 245],
    [244, 180, 64],
    [72, 187, 140],
    [155, 105, 230],
    [64, 190, 210],
];

/// The demo's pictures for the screens, made in memory: `<base>/ig/<n>.png` is one colour of its own.
struct DemoPictures {
    base: String,
}

#[async_trait]
impl PictureFetch for DemoPictures {
    async fn picture(
        &self,
        url: &str,
        _headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String> {
        let n = url
            .strip_prefix(&format!("{}/ig/", self.base))
            .and_then(|rest| rest.strip_suffix(".png"))
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| format!("The demo has no picture at {url}."))?;
        Ok(png_of(480, 480, COLOURS[n % COLOURS.len()]))
    }
}

/// Instagram stood in for, its pictures served at `<base>/ig/<n>.png` (see the module).
pub struct DemoPlatform {
    demo: Arc<Demo>,
    signed_out: bool,
}

impl DemoPlatform {
    /// `signed_out`: the app starts without the demo's session (TS `TURBODL_INSTAGRAM_DEMO_SIGNED_OUT`).
    pub fn new(base: &str, signed_out: bool) -> Self {
        let base = base.trim_end_matches('/').to_string();
        Self {
            demo: Arc::new(Demo {
                profiles: demo_profiles(&base),
                base,
            }),
            signed_out,
        }
    }
}

/// The demo's REST answers, shared.
struct SharedDemo(Arc<Demo>);

#[async_trait]
impl HttpGet for SharedDemo {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.0.get(url, headers, cancel).await
    }
}

impl InstagramPlatform for DemoPlatform {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        self.demo.clone()
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        self.demo.clone()
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        Arc::new(MemoryCrypt)
    }

    fn agent(&self) -> Agent {
        Agent::default()
    }

    fn get(&self) -> Box<dyn HttpGet> {
        Box::new(SharedDemo(self.demo.clone()))
    }

    fn collections(&self) -> Arc<dyn CollectionsSource> {
        self.demo.clone()
    }

    fn clock(&self) -> Arc<dyn PaceClock> {
        Arc::new(ShortWaits(SystemClock::new()))
    }

    fn pictures(&self) -> Arc<dyn PictureFetch> {
        Arc::new(DemoPictures {
            base: self.demo.base.clone(),
        })
    }

    fn start_session(&self) -> Option<Vec<BrowserCookie>> {
        (!self.signed_out).then(|| vec![demo_cookie()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://127.0.0.1:9/";

    fn platform() -> DemoPlatform {
        DemoPlatform::new(BASE, false)
    }

    fn ids(outcome: FindOutcome) -> Vec<String> {
        match outcome {
            FindOutcome::Items { items, .. } => items
                .into_iter()
                .map(|i| i.media_id.unwrap_or_default())
                .collect(),
            other => panic!("no items: {other:?}"),
        }
    }

    #[tokio::test]
    async fn finds_three_photos_for_any_link_and_the_signed_out_accounts_two() {
        let pages = platform().pages();
        let find = |link: InstagramLink| {
            let pages = pages.clone();
            async move { pages.find(&link, Vec::new(), None).await }
        };
        let post = find(InstagramLink::Post { code: "C1".into() }).await;
        let FindOutcome::Items { items, .. } = &post else {
            panic!("{post:?}");
        };
        assert_eq!(items[0].url, "http://127.0.0.1:9/ig/0.png");
        assert_eq!(
            items[0].thumbnail.as_deref(),
            Some("http://127.0.0.1:9/ig/0.png")
        );
        assert_eq!((items[0].width, items[0].height), (Some(64), Some(64)));
        assert_eq!(ids(post), ["demo0", "demo1", "demo2"]);
        let public = find(InstagramLink::Post { code: "DP2".into() }).await;
        let FindOutcome::Items { items, .. } = &public else {
            panic!("{public:?}");
        };
        assert_eq!(items[0].owner.as_deref(), Some("demo.public"));
        assert_eq!(ids(public), ["DP2-1", "DP2-2"]);
        assert_eq!(
            ids(find(InstagramLink::Highlight {
                id: "17900000000000002".into()
            })
            .await),
            ["h17900000000000002-1", "h17900000000000002-2"]
        );
        assert_eq!(
            find(InstagramLink::Post { code: "DP5".into() }).await,
            FindOutcome::SignInOnly
        );
        assert_eq!(
            find(InstagramLink::Highlight {
                id: GONE_HIGHLIGHT.into()
            })
            .await,
            FindOutcome::SignedOut { at: None }
        );
    }

    #[tokio::test]
    async fn signs_in_as_the_demo_and_starts_signed_in_unless_asked_not_to() {
        let p = platform();
        assert_eq!(
            p.sign_in_window().sign_in(None, &[]).await,
            Ok(Some(vec![demo_cookie()]))
        );
        assert_eq!(p.start_session(), Some(vec![demo_cookie()]));
        assert_eq!(DemoPlatform::new(BASE, true).start_session(), None);
        assert!(!p.crypt().available());
    }

    #[tokio::test]
    async fn serves_saved_as_demo_user_all_on_two_pages_and_trips() {
        let get = platform().get();
        let ask = |url: &'static str| {
            let get = &get;
            async move {
                let answer = get
                    .get(url, &Headers::new(), &CancellationToken::new())
                    .await
                    .unwrap();
                serde_json::from_str::<Value>(&answer.body).unwrap()
            }
        };
        let form = ask("https://www.instagram.com/api/v1/accounts/edit/web_form_data/").await;
        assert_eq!(form["form_data"]["username"], "demo.user");
        let first = ask("https://www.instagram.com/api/v1/feed/saved/posts/").await;
        assert_eq!(first["next_max_id"], "page2");
        assert_eq!(first["items"][0]["media"]["carousel_media"][1]["pk"], "d1b");
        let second = ask("https://www.instagram.com/api/v1/feed/saved/posts/?max_id=page2").await;
        assert_eq!(second["more_available"], false);
        assert_eq!(second["items"][2]["media"]["pk"], "d6");
        let trips = ask("https://www.instagram.com/api/v1/feed/collection/demo-trips/posts/").await;
        assert_eq!(trips["items"][0]["media"]["code"], "Dt1");
    }

    #[tokio::test]
    async fn pages_a_profile_and_its_tray_and_shows_its_first_two_posts_as_tagged() {
        let pages = platform().pages();
        let public = pages.open("demo.public", Vec::new());
        assert!(public.limited());
        assert_eq!(public.profile().await.unwrap().username, "demo.public");
        let first = public.page(None, None).await.unwrap();
        assert_eq!(first.next.as_deref(), Some("1"));
        assert_eq!(first.posts[0].code.as_deref(), Some("DP1"));
        assert_eq!(first.posts[0].unread, Some(true));
        let last = public.page(Some("2"), None).await.unwrap();
        assert_eq!(last.next, None);
        assert_eq!(public.tray_cursor().as_deref(), Some("tray2"));
        let more = public.more_highlights(None).await.unwrap().unwrap();
        assert_eq!(more[0].title, "Food");
        assert_eq!(public.highlights().len(), 2);
        assert_eq!(public.tray_cursor(), None);
        assert_eq!(public.more_highlights(None).await.unwrap(), None);
        let tagged = pages.open_tagged("demo.public", Vec::new());
        tagged.load().await.unwrap();
        let posts = tagged.page(None, None).await.unwrap().posts;
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[0].items[0].media_id.as_deref(),
            Some("DP1-post-tagged")
        );
        let plain = pages
            .open("demo.plain", Vec::new())
            .page(None, None)
            .await
            .unwrap();
        assert_eq!(plain.posts[1].items[0].kind, InstagramMediaKind::Video);
        assert_eq!(plain.posts[0].pinned, Some(true));
        assert!(pages.open("nobody", Vec::new()).profile().await.is_err());
        assert!(
            pages
                .open_tagged("nobody", Vec::new())
                .load()
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn waits_no_longer_than_20_ms() {
        let clock = platform().clock();
        let started = std::time::Instant::now();
        clock.wait(60_000, None).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
