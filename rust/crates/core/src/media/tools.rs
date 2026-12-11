//! yt-dlp and Deno download/refresh, and where ffmpeg lives (TS `media/tools.ts`, `paths.ts`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::engine::http::{EngineError, Headers, HttpClient};

const YTDLP_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const DENO_BASE: &str = "https://github.com/denoland/deno/releases/latest/download";
const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);

/// Reports progress text ("Preparing video tools: downloading yt-dlp…").
pub type StatusFn = Arc<dyn Fn(&str) + Send + Sync>;
/// Runs `yt-dlp -U` (replaceable in tests).
pub type UpdateFn = Arc<dyn Fn(PathBuf) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPaths {
    pub ytdlp: PathBuf,
    pub deno: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
}

#[derive(Clone)]
pub struct ToolOptions {
    pub ffmpeg_path: Option<PathBuf>,
    /// `std::env::consts::OS` values: "windows", "macos", "linux".
    pub os: String,
    /// `std::env::consts::ARCH` values: "x86_64", "aarch64".
    pub arch: String,
    pub ytdlp_base_url: String,
    pub deno_base_url: String,
    pub run_update: Option<UpdateFn>,
}

impl ToolOptions {
    /// The host platform and the real release locations.
    pub fn for_host(ffmpeg_path: Option<PathBuf>) -> Self {
        Self {
            ffmpeg_path,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            ytdlp_base_url: YTDLP_BASE.into(),
            deno_base_url: DENO_BASE.into(),
            run_update: None,
        }
    }
}

pub fn ytdlp_asset_name(os: &str) -> &'static str {
    match os {
        "windows" => "yt-dlp.exe",
        "macos" => "yt-dlp_macos",
        "linux" => "yt-dlp_linux",
        _ => "yt-dlp",
    }
}

pub fn deno_asset_name(os: &str, arch: &str) -> Option<String> {
    if os == "windows" {
        return Some("deno-x86_64-pc-windows-msvc.zip".into());
    }
    let cpu = match arch {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        _ => return None,
    };
    match os {
        "macos" => Some(format!("deno-{cpu}-apple-darwin.zip")),
        "linux" => Some(format!("deno-{cpu}-unknown-linux-gnu.zip")),
        _ => None,
    }
}

type SharedEnsure = Shared<BoxFuture<'static, Result<ToolPaths, String>>>;

struct Inner {
    dir: PathBuf,
    client: HttpClient,
    options: ToolOptions,
    in_flight: Mutex<Option<SharedEnsure>>,
}

/// Cheap to clone; every clone shares the same in-flight `ensure`.
#[derive(Clone)]
pub struct ToolManager {
    inner: Arc<Inner>,
}

impl ToolManager {
    pub fn new(dir: PathBuf, client: HttpClient, options: ToolOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                client,
                options,
                in_flight: Mutex::new(None),
            }),
        }
    }

    pub fn ytdlp_path(&self) -> PathBuf {
        self.inner.ytdlp_path()
    }

    pub fn deno_path(&self) -> PathBuf {
        self.inner.deno_path()
    }

    /// Make sure yt-dlp (required) and Deno (optional) exist; downloads them once.
    pub async fn ensure(&self) -> Result<ToolPaths, String> {
        self.ensure_with_status(None).await
    }

    /// Like `ensure`; `on_status` is used only if this call starts the download (callers that join
    /// one already in flight get its callback, as in the TS).
    pub async fn ensure_with_status(
        &self,
        on_status: Option<StatusFn>,
    ) -> Result<ToolPaths, String> {
        let shared = {
            let mut slot = self.inner.in_flight.lock().expect("tools lock");
            match slot.as_ref() {
                Some(running) => running.clone(),
                None => {
                    let inner = self.inner.clone();
                    let fut: BoxFuture<'static, Result<ToolPaths, String>> = async move {
                        let result = inner.do_ensure(on_status).await;
                        inner.in_flight.lock().expect("tools lock").take();
                        result
                    }
                    .boxed();
                    let shared = fut.shared();
                    *slot = Some(shared.clone());
                    shared
                }
            }
        };
        shared.await
    }

    /// Runs `yt-dlp -U` when the binary is older than `max_age`, then marks it fresh.
    pub async fn update_if_stale(&self, max_age: Duration) {
        let path = self.ytdlp_path();
        let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
            return;
        };
        if SystemTime::now()
            .duration_since(modified)
            .map(|age| age < max_age)
            .unwrap_or(true)
        {
            return;
        }
        match &self.inner.options.run_update {
            Some(run) => run(path.clone()).await,
            None => run_ytdlp_update(&path).await,
        }
        if let Ok(file) = std::fs::File::options().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

impl Inner {
    fn ytdlp_path(&self) -> PathBuf {
        let name = if self.options.os == "windows" {
            "yt-dlp.exe"
        } else {
            "yt-dlp"
        };
        self.dir.join(name)
    }

    fn deno_path(&self) -> PathBuf {
        let name = if self.options.os == "windows" {
            "deno.exe"
        } else {
            "deno"
        };
        self.dir.join("deno").join(name)
    }

    async fn do_ensure(&self, on_status: Option<StatusFn>) -> Result<ToolPaths, String> {
        let status = |message: &str| {
            if let Some(report) = &on_status {
                report(message);
            }
        };
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| EngineError::from(e).describe())?;
        let ytdlp = self.ytdlp_path();
        if !ytdlp.exists() {
            status("Preparing video tools: downloading yt-dlp…");
            let url = format!(
                "{}/{}",
                self.options.ytdlp_base_url,
                ytdlp_asset_name(&self.options.os)
            );
            self.download_file(&url, &ytdlp)
                .await
                .map_err(|e| e.describe())?;
            make_executable(&ytdlp);
        }
        let deno_path = self.deno_path();
        let mut deno = deno_path.exists().then(|| deno_path.clone());
        if deno.is_none()
            && let Some(asset) = deno_asset_name(&self.options.os, &self.options.arch)
        {
            status("Preparing video tools: downloading Deno…");
            if self.install_deno(&asset, &deno_path).await.is_ok() && deno_path.exists() {
                deno = Some(deno_path);
            }
        }
        Ok(ToolPaths {
            ytdlp,
            deno,
            ffmpeg: self.options.ffmpeg_path.clone(),
        })
    }

    /// Deno is optional: any failure here just means "no Deno".
    async fn install_deno(&self, asset: &str, deno_path: &Path) -> Result<(), String> {
        let zip_path = self.dir.join(asset);
        let url = format!("{}/{asset}", self.options.deno_base_url);
        self.download_file(&url, &zip_path)
            .await
            .map_err(|e| e.describe())?;
        let dest = deno_path
            .parent()
            .expect("deno path has a parent")
            .to_path_buf();
        tokio::fs::create_dir_all(&dest)
            .await
            .map_err(|e| e.to_string())?;
        let archive = zip_path.clone();
        tokio::task::spawn_blocking(move || extract_zip(&archive, &dest))
            .await
            .map_err(|e| e.to_string())??;
        let _ = tokio::fs::remove_file(&zip_path).await;
        if deno_path.exists() {
            make_executable(deno_path);
        }
        Ok(())
    }

    /// Download to `<dest>.download`, then rename over `dest`.
    async fn download_file(&self, url: &str, dest: &Path) -> Result<(), EngineError> {
        let response = self
            .client
            .get(url, &Headers::new(), None, &CancellationToken::new())
            .await?;
        let status = response.status().as_u16();
        if status >= 400 {
            return Err(EngineError::Http(status));
        }
        let mut tmp = dest.as_os_str().to_owned();
        tmp.push(".download");
        let tmp = PathBuf::from(tmp);
        let written = write_body(response, &tmp).await;
        if let Err(err) = written {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(err);
        }
        if let Err(err) = tokio::fs::rename(&tmp, dest).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(err.into());
        }
        Ok(())
    }
}

async fn write_body(response: reqwest::Response, tmp: &Path) -> Result<(), EngineError> {
    let mut file = tokio::fs::File::create(tmp).await?;
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        file.write_all(&chunk?).await?;
    }
    file.flush().await?;
    Ok(())
}

/// The `zip` crate stands in for TS's `unzip.ts` / bsdtar: one implementation on every OS, and it
/// rejects entries that would escape `dest`.
fn extract_zip(zip: &Path, dest: &Path) -> Result<(), String> {
    let file = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|_| "The archive is damaged.".to_string())?;
    archive
        .extract(dest)
        .map_err(|_| "The archive is damaged.".to_string())
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

async fn run_ytdlp_update(ytdlp: &Path) {
    let mut command = tokio::process::Command::new(ytdlp);
    command
        .arg("-U")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if let Ok(mut child) = command.spawn() {
        let _ = tokio::time::timeout(UPDATE_TIMEOUT, child.wait()).await;
    }
}

/// The ffmpeg TurboDL should use: the one next to the executable (packaged app), else the dev
/// copies found by walking up from it: Linux's `build/ffmpeg-linux/ffmpeg` (BtbN build, fetched by
/// `scripts/fetch-ffmpeg-linux.mjs`), then `node_modules/ffmpeg-static/ffmpeg[.exe]`.
pub fn ffmpeg_path(exe_dir: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let bundled = exe_dir.join(name);
    if bundled.is_file() {
        return Some(bundled);
    }
    for dir in exe_dir.ancestors() {
        let mut candidates = Vec::new();
        if cfg!(target_os = "linux") {
            candidates.push(dir.join("apps/desktop/build/ffmpeg-linux/ffmpeg"));
            candidates.push(dir.join("build/ffmpeg-linux/ffmpeg"));
        }
        candidates.push(
            dir.join("apps/desktop/node_modules/ffmpeg-static")
                .join(name),
        );
        candidates.push(dir.join("node_modules/ffmpeg-static").join(name));
        if let Some(found) = candidates.into_iter().find(|c| c.is_file()) {
            return Some(found);
        }
    }
    None
}
