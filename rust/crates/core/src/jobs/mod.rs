//! Jobs (TS `apps/desktop/src/main/jobs`): what the Instagram screens run as jobs ("Back up this profile", a
//! profile list's rows) and, later, the API's and the bot's jobs: their records and registry, following downloads,
//! and Instagram's jobs.

pub mod follow_downloads;
pub mod job_record;
pub mod kind;
pub mod model;
pub mod registry;
