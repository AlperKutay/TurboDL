//! The download task for each kind of record.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::model::{DownloadKind, DownloadRecord, DownloadStatus};

use crate::settings_io::SharedSettings;

pub const VIDEO_NOT_SUPPORTED: &str = "Video downloads are not supported in this build yet.";

/// The segmented HTTP engine for `http` records. Video records (`ytdlp`, `stream`, e.g. from a
/// state.json the Electron app wrote) end at once with an error: fetching their page address as a
/// plain file would save the page under the video's name.
pub fn create_task(
    record: DownloadRecord,
    settings: &SharedSettings,
    client: &HttpClient,
) -> Arc<dyn TaskHandle> {
    match record.kind {
        DownloadKind::Http => {
            let settings = settings.clone();
            let max = Arc::new(move || {
                settings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .max_connections as usize
            });
            Arc::new(HttpDownloadTask::new(
                record,
                HttpTaskOptions::new(max),
                client.clone(),
            ))
        }
        DownloadKind::Ytdlp | DownloadKind::Stream => Arc::new(UnsupportedTask {
            record: Mutex::new(record),
        }),
    }
}

/// A task this build can't run: it touches no network and no file.
struct UnsupportedTask {
    record: Mutex<DownloadRecord>,
}

impl TaskHandle for UnsupportedTask {
    fn record(&self) -> DownloadRecord {
        self.record
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn speed(&self) -> f64 {
        0.0
    }

    fn eta(&self) -> Option<f64> {
        None
    }

    fn connections(&self) -> usize {
        0
    }

    fn note(&self) -> Option<String> {
        None
    }

    fn pause(&self) {}

    fn start(self: Arc<Self>) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        {
            let mut record = self.record.lock().unwrap_or_else(|e| e.into_inner());
            record.status = DownloadStatus::Error;
            record.error = Some(VIDEO_NOT_SUPPORTED.to_string());
        }
        Box::pin(std::future::ready(()))
    }
}
