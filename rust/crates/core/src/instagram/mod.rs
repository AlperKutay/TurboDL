//! Instagram: pure parsers and data (TS `packages/shared/src/instagram`), then the helpers and file stores around
//! them (TS `apps/desktop/src/main/instagram`).

pub mod agent;
pub mod backup;
pub mod backups;
pub mod collections;
pub mod collections_cache;
pub mod driver;
pub mod fake_page;
pub mod fetch_media;
pub mod files;
pub mod finder;
pub mod folders;
pub mod item_download;
pub mod js_json;
pub mod json;
pub mod lane;
pub mod ledger;
pub mod links;
pub mod media;
pub mod options;
pub mod pacer;
pub mod partition;
pub mod posts_request;
pub mod profile;
pub mod profile_feed;
pub mod profile_index;
pub mod profile_list;
pub mod reading;
pub mod reports;
pub mod saved;
pub mod saved_client;
pub mod session;
pub mod signed_out;
pub mod tagged;
pub mod tagged_feed;
pub mod texts;
