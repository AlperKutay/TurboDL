//! Constants shared across the app (values match the TypeScript sources).

pub const APP_ID: &str = "turbodl";
/// What the app's commands answer once its quit began (TS `telegram/service.ts`'s closed service).
pub const QUITTING: &str = "TurboDL is quitting.";
pub const DEFAULT_BRIDGE_PORT: u16 = 47123;
pub const EXTENSION_ORIGIN: &str = "chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea";
/// Suffix of the temp file a download is written to until it completes.
pub const TEMP_SUFFIX: &str = ".turbodl";
pub const MIB: u64 = 1024 * 1024;
pub const MIN_SEGMENT_SIZE: u64 = MIB;
pub const MIN_SPLIT_REMAINING: u64 = 2 * MIB;
/// Largest request body the bridge accepts.
pub const BODY_LIMIT: usize = 1024 * 1024;
pub const MAX_COOKIES: usize = 300;
pub const MAX_MEDIA_ITEMS: usize = 50;
