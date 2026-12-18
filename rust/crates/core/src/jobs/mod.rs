//! Jobs (TS `apps/desktop/src/main/jobs`): what the Instagram screens run as jobs ("Back up this profile", a
//! profile list's rows) and the API's jobs: their records and registry, following downloads, file, page and stream
//! links (web jobs, sharing a few places), Instagram's jobs, and post lists.

pub mod backup_follower;
pub mod follow_downloads;
pub mod gate;
pub mod instagram_job;
pub mod job_record;
pub mod kind;
pub mod list_jobs;
pub mod model;
pub mod posts_job;
pub mod profile_lists;
pub mod registry;
pub mod screen_job;
pub mod web_job;
