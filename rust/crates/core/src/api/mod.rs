//! The local jobs API's contract (TS `packages/shared/src/api.ts` and the request parsers of `api-routes.ts`): what
//! clients get and send, and the requests read by hand, with the TS checks and texts, before any job sees them.

pub mod file;
pub mod model;
pub mod parse;

pub use file::{ApiFileWrite, api_token, held_code, write_api_file, write_api_file_with};
pub use model::{
    ApiFile, ApiInfo, ApiLaunch, InstagramLoginResult, ListOptions, ListRequest, api_features,
};
pub use parse::{
    LIST_OPTION_DEFAULTS, ParsedListRequest, is_absolute_path, parse_iso_time, parse_iso_time_ms,
    parse_job_request, parse_list_request, posix_is_absolute, since_seconds, win32_is_absolute,
};

/// Version of the local jobs API; clients check it against `api.json`.
pub const API_VERSION: u32 = 1;
/// Name of the file in the user data folder that tells clients how to reach the app.
pub const API_FILE: &str = "api.json";
