//! Clipboard watching (TS `clipboard-watcher.ts` plus the `watchClipboard` wiring of
//! `controller.ts`): a task polls the clipboard's text and hands what was copied after it
//! started to [`AppCore::handle_clipboard_text`]; whatever was there before is ignored.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::core::{AppCore, CoreEvent};

/// TS `ClipboardWatcher`'s default: one read per second.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Reads the clipboard's text (injected so tests never touch the owner's clipboard).
#[async_trait]
pub trait ClipboardReader: Send + Sync {
    /// The clipboard's text, `""` when it holds none; `Err` when it can't be read right now
    /// (another app may hold it).
    async fn read(&self) -> Result<String, String>;
}

/// The system clipboard, read on a blocking thread.
pub struct SystemClipboard;

#[async_trait]
impl ClipboardReader for SystemClipboard {
    async fn read(&self) -> Result<String, String> {
        tokio::task::spawn_blocking(|| {
            match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                Ok(text) => Ok(text),
                // an image or a file list: no text, as `clipboard.readText()` answers ""
                Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
                Err(err) => Err(err.to_string()),
            }
        })
        .await
        .map_err(|err| err.to_string())?
    }
}

/// Polls a clipboard and reports text copied after `start`. Stops when dropped.
pub struct ClipboardWatcher {
    task: JoinHandle<()>,
}

impl ClipboardWatcher {
    /// Must be called inside a tokio runtime. `on_text` gets every new non-empty text once;
    /// a read that fails counts as "no change".
    pub fn start(
        reader: Arc<dyn ClipboardReader>,
        interval: Duration,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        let task = tokio::spawn(async move {
            let mut last = reader.read().await.unwrap_or_default();
            let mut ticks = tokio::time::interval_at(Instant::now() + interval, interval);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let Ok(text) = reader.read().await else {
                    continue;
                };
                if text == last {
                    continue;
                }
                last.clone_from(&text);
                if !text.is_empty() {
                    on_text(text);
                }
            }
        });
        Self { task }
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Watches the clipboard while the `watchClipboard` setting is on, handing copied text to the
/// core; follows the setting as it changes. Abort the returned task to end it.
pub fn follow_setting(
    core: Arc<AppCore>,
    reader: Arc<dyn ClipboardReader>,
    interval: Duration,
) -> JoinHandle<()> {
    // subscribed before the snapshot is taken, so a change in between is not missed
    let mut events = core.subscribe();
    let enabled = core.snapshot().settings.watch_clipboard;
    tokio::spawn(async move {
        let mut watcher = None;
        let apply = |on: bool, watcher: &mut Option<ClipboardWatcher>| {
            if on && watcher.is_none() {
                let core = core.clone();
                *watcher = Some(ClipboardWatcher::start(
                    reader.clone(),
                    interval,
                    Arc::new(move |text| {
                        // `spawn` so that quitting waits for the link check to end
                        drop(core.spawn(move |core| async move {
                            core.handle_clipboard_text(&text).await;
                        }));
                    }),
                ));
            } else if !on {
                *watcher = None;
            }
        };
        apply(enabled, &mut watcher);
        while let Some(event) = events.recv().await {
            match event {
                CoreEvent::Settings(settings) => apply(settings.watch_clipboard, &mut watcher),
                CoreEvent::Resync(snapshot) => {
                    apply(snapshot.settings.watch_clipboard, &mut watcher);
                }
                _ => {}
            }
        }
    })
}
