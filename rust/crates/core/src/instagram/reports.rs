//! A debug dump of what an Instagram page held (TS `reports.ts`).

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// How many of its own reports a folder keeps, the newest.
const KEEP: usize = 5;

#[derive(Serialize)]
struct Report<'a> {
    url: &'a str,
    documents: &'a [String],
}

/// What an Instagram page held when nothing readable was on it, as `<folder>/<time><suffix>`
/// (`{ "url": …, "documents": […] }`). Only the newest `keep` reports with that suffix stay; other files in the
/// folder are left alone. Never fails: a report that can't be written doesn't change why the page failed.
pub struct ReportWriter {
    folder: PathBuf,
    suffix: String,
    keep: usize,
    now: Box<dyn Fn() -> u64 + Send + Sync>,
    warn: Warn,
}

/// Told when a report can't be written: what failed, and why.
type Warn = Box<dyn Fn(&str, &io::Error) + Send + Sync>;

impl ReportWriter {
    pub fn new(folder: impl Into<PathBuf>, suffix: &str) -> Self {
        Self {
            folder: folder.into(),
            suffix: suffix.to_string(),
            keep: KEEP,
            now: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            }),
            warn: Box::new(|message, err| eprintln!("{message} {err}")),
        }
    }

    /// How many reports stay (default 5).
    pub fn keep(mut self, keep: usize) -> Self {
        self.keep = keep;
        self
    }

    /// The report's time, in ms.
    pub fn now(mut self, now: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.now = Box::new(now);
        self
    }

    /// Where a report that can't be written is told (default: stderr).
    pub fn warn(mut self, warn: impl Fn(&str, &io::Error) + Send + Sync + 'static) -> Self {
        self.warn = Box::new(warn);
        self
    }

    pub fn write(&self, url: &str, documents: &[String]) {
        if let Err(err) = self.try_write(url, documents) {
            (self.warn)("Could not write the Instagram report:", &err);
        }
    }

    fn try_write(&self, url: &str, documents: &[String]) -> io::Result<()> {
        fs::create_dir_all(&self.folder)?;
        let text = serde_json::to_string(&Report { url, documents }).map_err(io::Error::other)?;
        fs::write(
            self.folder.join(format!("{}{}", (self.now)(), self.suffix)),
            text,
        )?;
        let mut reports: Vec<(f64, String)> = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(&self.suffix) else {
                continue;
            };
            if !stem.is_empty()
                && stem.bytes().all(|b| b.is_ascii_digit())
                && let Ok(time) = stem.parse::<f64>()
            {
                reports.push((time, name));
            }
        }
        reports.sort_by(|a, b| a.1.cmp(&b.1));
        reports.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, name) in reports.into_iter().skip(self.keep) {
            let _ = fs::remove_file(self.folder.join(name));
        }
        Ok(())
    }
}
