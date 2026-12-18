//! User settings: the shape of `settings.json`, defaults and normalisation of untrusted input.
//! Port of `apps/desktop/src/main/settings.ts`.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::categories::DEFAULT_CAPTURE_EXTENSIONS;
use crate::consts::DEFAULT_BRIDGE_PORT;
use crate::model::AfterAllAction;

/// Largest integer a JavaScript number holds exactly (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
/// Longest wait between a profile list's profiles, minutes.
const WAIT_MAX_MINUTES: u64 = 1440;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterAll {
    None,
    Sleep,
    Shutdown,
    Quit,
}

impl AfterAll {
    /// The action to run once the scheduler has nothing left; `None` for "do nothing".
    pub fn action(self) -> Option<AfterAllAction> {
        match self {
            Self::None => None,
            Self::Sleep => Some(AfterAllAction::Sleep),
            Self::Shutdown => Some(AfterAllAction::Shutdown),
            Self::Quit => Some(AfterAllAction::Quit),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulerSettings {
    pub enabled: bool,
    /// "HH:MM"
    pub start_time: String,
    /// "HH:MM" or none
    pub stop_time: Option<String>,
    pub after_all: AfterAll,
}

/// What an Instagram profile backup saves: which parts of the account, and which kinds of media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveOptions {
    pub posts: bool,
    pub highlights: bool,
    pub tagged: bool,
    pub photos: bool,
    pub videos: bool,
}

pub const DEFAULT_SAVE_OPTIONS: SaveOptions = SaveOptions {
    posts: true,
    highlights: true,
    tagged: true,
    photos: true,
    videos: true,
};

/// The random wait between a profile list's profiles, in minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWait {
    pub min: u32,
    pub max: u32,
}

pub const DEFAULT_LIST_WAIT: ListWait = ListWait { min: 2, max: 5 };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramSettings {
    pub enabled: bool,
    /// The one private chat the bot answers; none until a chat is paired.
    pub chat_id: Option<u64>,
}

pub const DEFAULT_TELEGRAM: TelegramSettings = TelegramSettings {
    enabled: false,
    chat_id: None,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub base_dir: String,
    pub max_connections: u32,
    pub max_concurrent: u32,
    pub confirm_before_download: bool,
    pub capture_enabled: bool,
    pub capture_extensions: Vec<String>,
    pub min_capture_size: u64,
    pub launch_at_login: bool,
    pub bridge_port: u16,
    pub close_to_tray: bool,
    pub notify_on_complete: bool,
    pub watch_clipboard: bool,
    /// Instagram downloads in a folder per account (`Instagram/<username>/`).
    pub instagram_by_account: bool,
    pub instagram_save: SaveOptions,
    pub list_wait: ListWait,
    pub scheduler: SchedulerSettings,
    pub telegram: TelegramSettings,
}

impl Settings {
    pub fn defaults(downloads_dir: &Path) -> Settings {
        Settings {
            base_dir: downloads_dir.join("TurboDL").to_string_lossy().into_owned(),
            max_connections: 8,
            max_concurrent: 3,
            confirm_before_download: true,
            capture_enabled: true,
            capture_extensions: DEFAULT_CAPTURE_EXTENSIONS
                .iter()
                .map(|e| (*e).to_string())
                .collect(),
            min_capture_size: 0,
            launch_at_login: false,
            bridge_port: DEFAULT_BRIDGE_PORT,
            close_to_tray: true,
            notify_on_complete: true,
            watch_clipboard: true,
            instagram_by_account: true,
            instagram_save: DEFAULT_SAVE_OPTIONS,
            list_wait: DEFAULT_LIST_WAIT,
            scheduler: SchedulerSettings {
                enabled: false,
                start_time: "02:00".into(),
                stop_time: None,
                after_all: AfterAll::None,
            },
            telegram: DEFAULT_TELEGRAM,
        }
    }
}

/// A finite number rounded like `Math.round` and clamped; the fallback for anything else.
fn clamp_int(value: Option<&Value>, min: u64, max: u64, fallback: u64) -> u64 {
    let Some(n) = value.and_then(Value::as_f64).filter(|n| n.is_finite()) else {
        return fallback;
    };
    let rounded = (n + 0.5).floor();
    if rounded <= min as f64 {
        min
    } else if rounded >= max as f64 {
        max
    } else {
        rounded as u64
    }
}

fn boolean(value: Option<&Value>, fallback: bool) -> bool {
    value.and_then(Value::as_bool).unwrap_or(fallback)
}

/// A whole number as JavaScript sees it (`5` and `5.0` both qualify).
fn whole_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && n.fract() == 0.0)
}

/// `HH:MM`, 24-hour.
fn is_time(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && matches!(
            (b[0], b[1]),
            (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3')
        )
        && matches!(b[3], b'0'..=b'5')
        && b[4].is_ascii_digit()
}

/// The minutes of a valid wait range: whole, from 0 to 1440, the most at least the least.
fn valid_wait(value: Option<&Value>) -> Option<ListWait> {
    let min = whole_number(value?.get("min"))?;
    let max = whole_number(value?.get("max"))?;
    (min >= 0.0 && max <= WAIT_MAX_MINUTES as f64 && max >= min).then_some(ListWait {
        min: min as u32,
        max: max as u32,
    })
}

/// A positive safe integer (the Telegram bot's `chat_id_problem` asks the same).
pub(crate) fn valid_chat_id(value: Option<&Value>) -> Option<u64> {
    let n = whole_number(value)?;
    (n > 0.0 && n <= MAX_SAFE_INTEGER as f64).then_some(n as u64)
}

pub fn normalize_extensions(list: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let Some(s) = item.as_str() else { continue };
        let ext = s.trim().to_lowercase();
        let ext = ext.trim_start_matches('.');
        let valid = (1..=10).contains(&ext.len())
            && ext
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if valid && !out.iter().any(|e| e == ext) {
            out.push(ext.to_string());
        }
    }
    out
}

/// Settings from untrusted input: every field is checked, clamped or replaced by its default.
pub fn normalize_settings(input: &Value, defaults: &Settings) -> Settings {
    let get = |key: &str| input.get(key);
    let sched = input.get("scheduler");
    let sched_get = |key: &str| sched.and_then(|s| s.get(key));
    let save = input.get("instagramSave");
    let save_get = |key: &str| save.and_then(|s| s.get(key));
    let telegram = input.get("telegram");
    let ds = &defaults.scheduler;
    let dsave = &defaults.instagram_save;

    Settings {
        base_dir: match get("baseDir").and_then(Value::as_str) {
            Some(s) if !s.trim().is_empty() => s.to_string(),
            _ => defaults.base_dir.clone(),
        },
        max_connections: clamp_int(
            get("maxConnections"),
            1,
            16,
            defaults.max_connections.into(),
        ) as u32,
        max_concurrent: clamp_int(get("maxConcurrent"), 1, 10, defaults.max_concurrent.into())
            as u32,
        confirm_before_download: boolean(
            get("confirmBeforeDownload"),
            defaults.confirm_before_download,
        ),
        capture_enabled: boolean(get("captureEnabled"), defaults.capture_enabled),
        capture_extensions: match get("captureExtensions").and_then(Value::as_array) {
            Some(list) => normalize_extensions(list),
            None => defaults.capture_extensions.clone(),
        },
        min_capture_size: clamp_int(
            get("minCaptureSize"),
            0,
            MAX_SAFE_INTEGER,
            defaults.min_capture_size,
        ),
        launch_at_login: boolean(get("launchAtLogin"), defaults.launch_at_login),
        bridge_port: clamp_int(get("bridgePort"), 1024, 65535, defaults.bridge_port.into()) as u16,
        close_to_tray: boolean(get("closeToTray"), defaults.close_to_tray),
        notify_on_complete: boolean(get("notifyOnComplete"), defaults.notify_on_complete),
        watch_clipboard: boolean(get("watchClipboard"), defaults.watch_clipboard),
        instagram_by_account: boolean(get("instagramByAccount"), defaults.instagram_by_account),
        instagram_save: SaveOptions {
            posts: boolean(save_get("posts"), dsave.posts),
            highlights: boolean(save_get("highlights"), dsave.highlights),
            tagged: boolean(save_get("tagged"), dsave.tagged),
            photos: boolean(save_get("photos"), dsave.photos),
            videos: boolean(save_get("videos"), dsave.videos),
        },
        list_wait: valid_wait(get("listWait")).unwrap_or(defaults.list_wait),
        scheduler: SchedulerSettings {
            enabled: boolean(sched_get("enabled"), ds.enabled),
            start_time: match sched_get("startTime").and_then(Value::as_str) {
                Some(t) if is_time(t) => t.to_string(),
                _ => ds.start_time.clone(),
            },
            stop_time: match sched_get("stopTime") {
                Some(Value::Null) => None,
                Some(Value::String(t)) if is_time(t) => Some(t.clone()),
                _ => ds.stop_time.clone(),
            },
            after_all: match sched_get("afterAll").and_then(Value::as_str) {
                Some("none") => AfterAll::None,
                Some("sleep") => AfterAll::Sleep,
                Some("shutdown") => AfterAll::Shutdown,
                Some("quit") => AfterAll::Quit,
                _ => ds.after_all,
            },
        },
        telegram: TelegramSettings {
            enabled: boolean(
                telegram.and_then(|t| t.get("enabled")),
                defaults.telegram.enabled,
            ),
            chat_id: valid_chat_id(telegram.and_then(|t| t.get("chatId"))),
        },
    }
}

/// `current` with a partial `patch` applied; the nested scheduler and telegram objects merge field by field.
pub fn merge_settings(current: &Settings, patch: &Value, defaults: &Settings) -> Settings {
    let Ok(Value::Object(base)) = serde_json::to_value(current) else {
        return normalize_settings(patch, defaults);
    };
    let mut merged = base.clone();
    if let Some(patch) = patch.as_object() {
        merged.extend(patch.clone());
        for nested in ["scheduler", "telegram"] {
            let mut object = base
                .get(nested)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(over) = patch.get(nested).and_then(Value::as_object) {
                object.extend(over.clone());
            }
            merged.insert(nested.to_string(), Value::Object(object));
        }
    }
    normalize_settings(&Value::Object(merged), defaults)
}
