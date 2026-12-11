//! The download task for each kind of record (TS controller `createTask`).

use std::path::PathBuf;
use std::sync::Arc;

use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::media::resolve::{Resolver, ResolverDeps, create_resolver};
use turbodl_core::media::stream_task::{StreamTask, StreamTaskOptions};
use turbodl_core::media::tools::{StatusFn, ToolManager};
use turbodl_core::media::ytdlp_process::YtdlpCommand;
use turbodl_core::media::ytdlp_task::{YtdlpTask, YtdlpTaskOptions};
use turbodl_core::model::{DownloadKind, DownloadRecord};

use crate::settings_io::SharedSettings;

/// Builds the task of a record: the segmented HTTP engine for `http`, yt-dlp's downloader for
/// `ytdlp`, TurboDL's own video engine for `stream` (with yt-dlp as its fallback). Made once per
/// app, so every task shares the app's tools manager (one yt-dlp download at a time) and one
/// resolver.
#[derive(Clone)]
pub struct TaskFactory {
    settings: SharedSettings,
    client: HttpClient,
    tools: ToolManager,
    ffmpeg_path: Option<PathBuf>,
    ytdlp_command: Option<YtdlpCommand>,
    resolver: Resolver,
}

impl TaskFactory {
    /// `tools`: the app's yt-dlp and Deno (`<data dir>/tools`); `ffmpeg_path`: the ffmpeg to join
    /// tracks with, if any; `ytdlp_command`: a stand-in for yt-dlp (tests).
    pub fn new(
        settings: SharedSettings,
        client: HttpClient,
        tools: ToolManager,
        ffmpeg_path: Option<PathBuf>,
        ytdlp_command: Option<YtdlpCommand>,
    ) -> Self {
        let resolver = create_resolver(ResolverDeps {
            client: client.clone(),
            tools: {
                let tools = tools.clone();
                Arc::new(move || {
                    let tools = tools.clone();
                    Box::pin(async move { tools.ensure().await })
                })
            },
            command: ytdlp_command.clone(),
        });
        Self {
            settings,
            client,
            tools,
            ffmpeg_path,
            ytdlp_command,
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
            command: self.ytdlp_command.clone(),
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
