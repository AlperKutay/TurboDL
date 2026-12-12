//! The screens' pictures (a grid's covers, a picker's thumbnails, the large preview): fetched through the platform
//! with Instagram's Referer and the browser's agent, never a cookie, and decoded off the UI thread. Instagram is the
//! demo (its pictures made in memory) or a fake that records what it was asked: nothing reaches the network.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use eframe::egui::{self, RawInput, ViewportId};
use tokio_util::sync::CancellationToken;
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::pictures::{PictureFetch, png_of};
use turbodl_app::instagram::platform::{InstagramPlatform, NOT_READ, NoInstagram};
use turbodl_app::ui::instagram::pictures::{Pictures, TILE};
use turbodl_core::engine::http::Headers;
use turbodl_core::instagram::agent::Agent;
use turbodl_core::instagram::driver::SignInWindow;
use turbodl_core::instagram::profile_pages::ProfilePages;
use turbodl_core::instagram::session::Crypt;

/// What the fake answers.
#[derive(Clone)]
enum Answer {
    Bytes(Vec<u8>),
    /// Never answers until called off.
    Hold,
}

/// Records each picture asked for, with its headers.
struct Recorded {
    answer: Answer,
    asked: Mutex<Vec<(String, Headers)>>,
}

#[async_trait]
impl PictureFetch for Recorded {
    async fn picture(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String> {
        self.asked
            .lock()
            .unwrap()
            .push((url.to_string(), headers.clone()));
        match &self.answer {
            Answer::Bytes(bytes) => Ok(bytes.clone()),
            Answer::Hold => {
                cancel.cancelled().await;
                Err("called off".into())
            }
        }
    }
}

/// The demo, its pictures from `pictures` and its agent `TestAgent/1`.
struct Pictured {
    demo: DemoPlatform,
    pictures: Arc<Recorded>,
}

impl InstagramPlatform for Pictured {
    fn pages(&self) -> Arc<dyn ProfilePages> {
        self.demo.pages()
    }

    fn sign_in_window(&self) -> Arc<dyn SignInWindow> {
        self.demo.sign_in_window()
    }

    fn crypt(&self) -> Arc<dyn Crypt> {
        self.demo.crypt()
    }

    fn agent(&self) -> Agent {
        "TestAgent/1".into()
    }

    fn pictures(&self) -> Arc<dyn PictureFetch> {
        self.pictures.clone()
    }
}

struct Rig {
    rt: tokio::runtime::Runtime,
    _root: tempfile::TempDir,
    core: Arc<AppCore>,
}

impl Rig {
    fn start(instagram: Arc<dyn InstagramPlatform>) -> Rig {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let options = StartOptions {
            port: Some(0),
            opener: Arc::new(NoOpener),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            instagram,
            quit_wait: Duration::from_secs(5),
            ..StartOptions::default()
        };
        let core = rt
            .block_on(AppCore::start(
                AppPaths {
                    data_dir: root.path().join("user"),
                    downloads_dir: root.path().join("Downloads"),
                },
                options,
            ))
            .unwrap();
        Rig {
            rt,
            _root: root,
            core,
        }
    }

    fn picture(
        &self,
        url: &str,
        side: u32,
    ) -> Result<turbodl_app::instagram::pictures::Picture, String> {
        let (core, url) = (self.core.clone(), url.to_string());
        self.rt
            .block_on(async move { core.instagram_picture(url, side).await })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let core = self.core.clone();
        let _ = self.rt.block_on(async move { core.shutdown().await });
    }
}

fn recorded(answer: Answer) -> Arc<Recorded> {
    Arc::new(Recorded {
        answer,
        asked: Mutex::default(),
    })
}

fn pictured(pictures: Arc<Recorded>) -> Arc<dyn InstagramPlatform> {
    Arc::new(Pictured {
        demo: DemoPlatform::new("http://127.0.0.1:9", false),
        pictures,
    })
}

#[test]
fn a_picture_comes_through_the_platform_with_instagrams_referer_and_the_agent_and_no_cookie() {
    let pictures = recorded(Answer::Bytes(png_of(800, 600, [200, 40, 40])));
    let rig = Rig::start(pictured(pictures.clone()));
    let url = "https://scontent.cdninstagram.com/v/p1.jpg";
    let picture = rig.picture(url, 400).unwrap();
    // made no larger than the side asked for, its shape kept
    assert_eq!(picture.size, [400, 300]);
    assert_eq!(picture.rgba.len(), 400 * 300 * 4);
    assert_eq!(&picture.rgba[..4], &[200, 40, 40, 255]);
    let asked = pictures.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    let (asked_url, headers) = &asked[0];
    assert_eq!(asked_url, url);
    let mut names: Vec<&str> = headers.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, ["Referer", "User-Agent"]);
    assert_eq!(headers["Referer"], "https://www.instagram.com/");
    assert_eq!(headers["User-Agent"], "TestAgent/1");
}

#[test]
fn a_small_picture_stays_as_it_is() {
    let pictures = recorded(Answer::Bytes(png_of(120, 90, [1, 2, 3])));
    let rig = Rig::start(pictured(pictures));
    let picture = rig.picture("https://cdn.example/small.png", 400).unwrap();
    assert_eq!(picture.size, [120, 90]);
}

#[test]
fn what_isnt_a_picture_answers_why() {
    let pictures = recorded(Answer::Bytes(b"<html>no</html>".to_vec()));
    let rig = Rig::start(pictured(pictures));
    assert!(rig.picture("https://cdn.example/x.jpg", 400).is_err());
}

#[test]
fn without_instagram_no_picture_is_asked_of_the_network() {
    let rig = Rig::start(Arc::new(NoInstagram));
    assert_eq!(
        rig.picture("https://cdn.example/x.jpg", 400).unwrap_err(),
        NOT_READ
    );
}

#[test]
fn the_demo_makes_its_pictures_itself_and_asks_nothing_else() {
    let rig = Rig::start(Arc::new(DemoPlatform::new("http://127.0.0.1:9/", false)));
    let picture = rig.picture("http://127.0.0.1:9/ig/1.png", 400).unwrap();
    assert!(picture.size[0] > 0 && picture.size[1] > 0);
    assert!(rig.picture("https://cdn.example/x.jpg", 400).is_err());
}

#[test]
fn a_picture_on_its_way_is_called_off_when_the_app_quits() {
    let pictures = recorded(Answer::Hold);
    let rig = Rig::start(pictured(pictures.clone()));
    let mut reply = rig.core.spawn(|core| async move {
        core.instagram_picture("https://cdn.example/held.jpg".into(), 400)
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while pictures.asked.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the picture was never asked for");
        std::thread::sleep(Duration::from_millis(5));
    }
    let core = rig.core.clone();
    let started = Instant::now();
    rig.rt
        .block_on(async move { core.shutdown().await })
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the quit took {:?}",
        started.elapsed()
    );
    assert_eq!(
        reply.try_take().map(|r| r.map(|p| p.size)),
        Some(Err("TurboDL is quitting.".to_string()))
    );
}

/// One frame of a plain context (the main window's viewport), drawing `draw`.
fn ui_frame(ctx: &egui::Context, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
    let mut draw = draw;
    let mut out = ctx.run_ui(RawInput::default(), |ui| draw(ui));
    out.textures_delta.clear();
    out
}

fn root_repaint(out: &egui::FullOutput) -> Duration {
    out.viewport_output[&ViewportId::ROOT].repaint_delay
}

/// The main window's pass is what starts a picture (`Pictures::pump`): a tile asking for a new one, whichever window
/// it is drawn in (a picker's runs no main pass), asks for that pass at once; asking again for one on its way
/// doesn't keep the main window busy.
#[test]
fn a_new_picture_asked_for_wakes_the_main_window_once() {
    let ctx = egui::Context::default();
    let pictures = Pictures::default();
    for _ in 0..5 {
        ui_frame(&ctx, |_| {});
    }
    assert!(
        root_repaint(&ui_frame(&ctx, |_| {})) > Duration::from_secs(1),
        "idle"
    );
    let out = ui_frame(&ctx, |ui| {
        assert!(
            pictures
                .get(ui.ctx(), "https://cdn.example/new.jpg", TILE)
                .is_none()
        );
    });
    assert_eq!(root_repaint(&out), Duration::ZERO);
    for _ in 0..2 {
        ui_frame(&ctx, |ui| {
            pictures.get(ui.ctx(), "https://cdn.example/new.jpg", TILE);
        });
    }
    let out = ui_frame(&ctx, |ui| {
        pictures.get(ui.ctx(), "https://cdn.example/new.jpg", TILE);
    });
    assert!(
        root_repaint(&out) > Duration::from_secs(1),
        "asked again: no new pass"
    );
}

/// A picture that couldn't be had leaves its tile blank, and isn't asked for again while the tile stays; once nobody
/// asked for it for a while (its tile scrolled away, its feed left) it is asked for afresh next time.
#[test]
fn a_picture_that_couldnt_be_had_is_asked_for_afresh_once_its_tile_went_away() {
    let fetched = recorded(Answer::Bytes(b"not a picture".to_vec()));
    let rig = Rig::start(pictured(fetched.clone()));
    let ctx = egui::Context::default();
    let pictures = Pictures::default();
    let url = "https://cdn.example/broken.jpg";
    let ask = |pictures: &Pictures| {
        ui_frame(&ctx, |ui| {
            assert!(
                pictures.get(ui.ctx(), url, TILE).is_none(),
                "never a picture"
            );
        });
        pictures.pump(&ctx, &rig.core);
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while fetched.asked.lock().unwrap().is_empty() || pictures.in_flight() > 0 {
        assert!(Instant::now() < deadline, "the picture's answer");
        ask(&pictures);
        std::thread::sleep(Duration::from_millis(10));
    }
    // still drawn: not asked again
    for _ in 0..20 {
        ask(&pictures);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fetched.asked.lock().unwrap().len(), 1);
    // gone from the screen a while, then shown again
    std::thread::sleep(Duration::from_millis(2200));
    pictures.pump(&ctx, &rig.core);
    let deadline = Instant::now() + Duration::from_secs(10);
    while fetched.asked.lock().unwrap().len() < 2 {
        assert!(Instant::now() < deadline, "asked for afresh");
        ask(&pictures);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(pictures.started(), 2);
}
