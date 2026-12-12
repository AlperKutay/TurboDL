//! What the windows are told of Instagram (TS `AppSnapshot` and `AppEvent`'s Instagram parts that `AppCore` adds in
//! this build, `OpenRequest`, `InstagramFindResult`).

use serde::{Deserialize, Serialize};

/// The session as the windows show it (TS: what `instagramAccount` answers without asking Instagram, and the
/// Rust-only memory-only warning).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramState {
    /// A session is kept (its `sessionid` hadn't expired when it last changed). The account's name and whether
    /// Instagram still takes the session come from `instagram_account`.
    pub signed_in: bool,
    /// No system keyring (Linux without Secret Service, or a test run): the session is kept in memory only and a
    /// sign-in lasts until the app quits. The windows may say so.
    pub memory_only: bool,
}
