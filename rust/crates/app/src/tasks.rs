//! The download task for each kind of record (TS controller `createTask`).

use std::path::PathBuf;
use std::sync::Arc;

use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::media::resolve::{Resolver, ResolverDeps, create_resolver};
use turbodl_core::media::stream_task::{StreamTask, StreamTaskOptions};
use turbodl_core::media::tools::{StatusFn, ToolManager, ToolOptions};
use turbodl_core::media::ytdlp_task::{YtdlpTask, YtdlpTaskOptions};
use turbodl_core::model::{DownloadKind, DownloadRecord};

use crate::settings_io::SharedSettings;

/// What the bridge answers for video requests until the media window exists.
pub const VIDEO_NOT_SUPPORTED: &str = "Video downloads are not supported in this build yet.";

/// Builds the task of a record: the segmented HTTP engine for `http`, yt-dlp's downloader for
/// `ytdlp`, TurboDL's own video engine for `stream` (with yt-dlp as its fallback). Made once per
/// app, so every task shares one tools manager (one yt-dlp download at a time) and one resolver.
#[derive(Clone)]
pub struct TaskFactory {
    settings: SharedSettings,
    client: HttpClient,
    tools: ToolManager,
    ffmpeg_path: Option<PathBuf>,
    resolver: Resolver,
}

impl TaskFactory {
    /// `tools_dir`: where yt-dlp and Deno are kept (`<data dir>/tools`); `ffmpeg_path`: the
    /// ffmpeg found next to the executable, if any.
    pub fn new(
        settings: SharedSettings,
        client: HttpClient,
        tools_dir: PathBuf,
        ffmpeg_path: Option<PathBuf>,
    ) -> Self {
        let tools = ToolManager::new(
            tools_dir,
            client.clone(),
            ToolOptions::for_host(ffmpeg_path.clone()),
        );
        let resolver = create_resolver(ResolverDeps {
            client: client.clone(),
            tools: {
                let tools = tools.clone();
                Arc::new(move || {
                    let tools = tools.clone();
                    Box::pin(async move { tools.ensure().await })
                })
            },
            command: None,
        });
        Self {
            settings,
            client,
            tools,
            ffmpeg_path,
            resolver,
        }
    }

    fn max_connections(&self) -> Arc<dyn Fn() -> usize + Send + Sync> {
        let settings = self.settings.clone();
        Arc::new(move || {
            settings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .max_connections as usize
        })
    }

    fn ytdlp_options(&self) -> YtdlpTaskOptions {
        let tools = self.tools.clone();
        YtdlpTaskOptions {
            tools: Arc::new(move |on_status: StatusFn| {
                let tools = tools.clone();
                Box::pin(async move { tools.ensure_with_status(Some(on_status)).await })
            }),
            connections: self.max_connections(),
            command: None,
        }
    }

    /// Called by the manager with its lock held: builds, touches no file and no network.
    pub fn create(&self, record: DownloadRecord) -> Arc<dyn TaskHandle> {
        match record.kind {
            DownloadKind::Http => Arc::new(HttpDownloadTask::new(
                record,
                HttpTaskOptions::new(self.max_connections()),
                self.client.clone(),
            )),
            DownloadKind::Ytdlp => Arc::new(YtdlpTask::new(record, self.ytdlp_options())),
            DownloadKind::Stream => {
                let ytdlp = self.ytdlp_options();
                Arc::new(StreamTask::new(
                    record,
                    StreamTaskOptions::new(
                        self.client.clone(),
                        self.max_connections(),
                        self.ffmpeg_path.clone(),
                        self.resolver.clone(),
                        Arc::new(move |shadow| {
                            Arc::new(YtdlpTask::new(shadow, ytdlp.clone())) as Arc<dyn TaskHandle>
                        }),
                    ),
                ))
            }
        }
    }
}
