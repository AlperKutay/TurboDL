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
        let mut staging = dest.as_os_str().to_owned();
        staging.push(".staging");
        let (archive, staging) = (zip_path.clone(), PathBuf::from(staging));
        let binary = deno_path
            .file_name()
            .expect("deno path has a name")
            .to_owned();
        let installed = tokio::task::spawn_blocking(move || {
            install_from_zip(&archive, &staging, &dest, &binary)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        let _ = tokio::fs::remove_file(&zip_path).await;
        installed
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
pub fn extract_zip(zip: &Path, dest: &Path) -> Result<(), String> {
    const DAMAGED: &str = "The archive is damaged.";
    let file = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| DAMAGED.to_string())?;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| DAMAGED.to_string())?;
        if entry.enclosed_name().is_none() {
            return Err(format!(
                "Unsafe path in the archive: {}",
                String::from_utf8_lossy(entry.name_raw())
            ));
        }
    }
    archive.extract(dest).map_err(|_| DAMAGED.to_string())
}

/// Extract into `staging` and move it to `dest` only when it holds `binary`, so a truncated or
/// corrupt archive never leaves a partial tool where `ensure` would trust it.
fn install_from_zip(
    zip: &Path,
    staging: &Path,
    dest: &Path,
    binary: &std::ffi::OsStr,
) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(staging);
    std::fs::create_dir_all(staging).map_err(|e| e.to_string())?;
    let result = extract_zip(zip, staging).and_then(|()| {
        let tool = staging.join(binary);
        if !tool.is_file() {
            return Err("The archive does not contain the tool.".to_string());
        }
        make_executable(&tool);
        let _ = std::fs::remove_dir_all(dest);
        std::fs::rename(staging, dest).map_err(|e| e.to_string())
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(staging);
    }
    result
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

fn ffmpeg_name() -> &'static str {
    if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    }
}

/// The ffmpeg TurboDL should use: the one next to the executable. Only when `allow_dev` (a debug
/// build; the TS uses dev locations only when not packaged) and the executable sits in a checkout
/// (a folder up from it holds `pnpm-workspace.yaml`), the dev copies found walking up to that
/// folder: see `ffmpeg_path_within`.
pub fn ffmpeg_path(exe_dir: &Path, allow_dev: bool) -> Option<PathBuf> {
    let checkout = exe_dir
        .ancestors()
        .find(|dir| dir.join("pnpm-workspace.yaml").is_file());
    match checkout {
        Some(root) if allow_dev => ffmpeg_path_within(exe_dir, Some(root)),
        _ => Some(exe_dir.join(ffmpeg_name())).filter(|bundled| bundled.is_file()),
    }
}

/// The ffmpeg next to the executable, else the dev copies found by walking up from it, up to
/// `root` (inclusive; `None`: the filesystem root): Linux's `build/ffmpeg-linux/ffmpeg` (BtbN
/// build, fetched by `scripts/fetch-ffmpeg-linux.mjs`), then
/// `node_modules/ffmpeg-static/ffmpeg[.exe]`.
pub fn ffmpeg_path_within(exe_dir: &Path, root: Option<&Path>) -> Option<PathBuf> {
    let name = ffmpeg_name();
    let bundled = exe_dir.join(name);
    if bundled.is_file() {
        return Some(bundled);
    }
    let mut levels = Vec::new();
    for dir in exe_dir.ancestors() {
        levels.push(dir);
        if Some(dir) == root {
            break;
        }
    }
    // Linux: the BtbN build wins over ffmpeg-static at any level, as in the TS.
    if cfg!(target_os = "linux") {
        let fetched = levels.iter().flat_map(|dir| {
            [
                dir.join("apps/desktop/build/ffmpeg-linux/ffmpeg"),
                dir.join("build/ffmpeg-linux/ffmpeg"),
            ]
        });
        if let Some(found) = fetched.into_iter().find(|c| c.is_file()) {
            return Some(found);
        }
    }
    levels
        .iter()
        .flat_map(|dir| {
            [
                dir.join("apps/desktop/node_modules/ffmpeg-static")
                    .join(name),
                dir.join("node_modules/ffmpeg-static").join(name),
            ]
        })
        .find(|c| c.is_file())
}
