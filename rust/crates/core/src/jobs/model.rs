//! A job as clients see it, and the events it sends (TS `packages/shared/src/api.ts`: `Job`, `JobEvent` and their
//! parts).

use serde::{Deserialize, Serialize};

use crate::instagram::options::JobOptions;
use crate::instagram::post_list::InstagramPostInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobKind {
    File,
    Media,
    InstagramPost,
    InstagramStory,
    InstagramHighlight,
    InstagramProfile,
    InstagramSaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    /// Done, failed or cancelled (TS `isJobEnded`).
    pub fn is_ended(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobReason {
    SignInRequired,
    RateLimited,
    Private,
    NotFound,
    Unsupported,
    Stopped,
    Error,
}

/// What a client sends to start a job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRequest {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<JobOptions>,
}

impl JobRequest {
    /// A request for `url` with nothing else.
    pub fn url(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    pub done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::js_number::option"
    )]
    pub speed: Option<f64>,
    /// What the job is doing, in words, when the counts don't say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub url: String,
    pub kind: JobKind,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<JobReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Only ever `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limited: Option<bool>,
    pub warnings: Vec<String>,
    pub files: Vec<String>,
    pub failed_items: u64,
    /// A backup job that failed only because its backups couldn't save these posts (or stories): everything else
    /// was saved, and they're tried again on the next run. Absent when it failed for anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed_items: Option<u64>,
    pub progress: JobProgress,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
}

/// What a job tells its followers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum JobEventBody {
    /// The job as it is: the first line of its event stream, and again when its kind changes.
    Job {
        job: Box<Job>,
    },
    State {
        state: JobState,
    },
    Progress {
        progress: JobProgress,
    },
    /// `existing`: set by backups (the file was already in place, or fetched now); absent for a followed download.
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing: Option<bool>,
    },
    /// One post of a post list, as it is read.
    Post {
        post: Box<InstagramPostInfo>,
    },
    Warning {
        message: String,
    },
    End {
        job: Box<Job>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    #[serde(flatten)]
    pub body: JobEventBody,
    pub job_id: String,
}
