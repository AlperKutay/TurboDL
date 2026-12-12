//! What the windows are told of Instagram (TS `AppSnapshot` and `AppEvent`'s Instagram parts that `AppCore` adds in
//! this build, `OpenRequest`, `InstagramFindResult`, `readProfileList`'s answer).

use serde::{Deserialize, Serialize};
use turbodl_core::instagram::media::InstagramItem;
use turbodl_core::instagram::profile_list::ParsedProfileList;

/// What the picker's page showed (TS `InstagramFindResult`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum InstagramFindResult {
    Items {
        items: Vec<InstagramItem>,
    },
    /// Instagram wants a sign-in; `at`: the check page the page landed on, where the sign-in window opens.
    SignedOut {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    Nothing,
    /// The picker was closed (or its read called off).
    Gone,
    /// Rust only: no page could be opened (no browser), with the reason for the user.
    Failed {
        message: String,
    },
}

/// The screen a link asked the main window for (TS `OpenRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "section", rename_all = "camelCase")]
pub enum OpenRequest {
    Saved,
    Profiles { username: String },
}

/// The session as the windows show it (TS: what `instagramAccount` answers without asking Instagram, and the
/// Rust-only memory-only warning).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramState {
    /// A session is kept (its `sessionid` hadn't expired when it last changed). The account's name and whether
    /// Instagram still takes the session come from `instagram_account`.
    pub signed_in: bool,
    /// No system keyring (Linux without Secret Service, or a test run): the session is kept in memory only and a
    /// sign-in lasts until the app quits. The windows may say so.
    pub memory_only: bool,
    /// Rust only: what the user should know about the kept session, when something went wrong with it (it couldn't
    /// be read at start, so the app started signed out; or a sign-in couldn't be kept in the keyring). Cleared by a
    /// sign-in that is kept, and by a sign-out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_note: Option<String>,
}

/// A profile list's .txt as read (TS `readProfileList`'s answer): named by its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileListText {
    pub name: String,
    pub list: ParsedProfileList,
}
