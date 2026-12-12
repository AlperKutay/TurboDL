//! What the hidden Instagram pages may load, and when a sign-in is done (TS `partition.ts`; the Electron cookie
//! conversions have no counterpart here).

use url::Url;

use super::media::is_sign_in_path;

fn hostname(address: &str) -> Option<(Url, String)> {
    let url = Url::parse(address).ok()?;
    let host = url.host_str()?.to_lowercase();
    Some((url, host))
}

/// Pages and requests the hidden browser may load: Instagram itself.
pub fn is_instagram_address(address: &str) -> bool {
    hostname(address).is_some_and(|(u, host)| {
        u.scheme() == "https" && (host == "instagram.com" || host.ends_with(".instagram.com"))
    })
}

/// Instagram's script hosts (static.cdninstagram.com and the other `*.cdninstagram.com` hosts).
pub fn is_instagram_script_host(address: &str) -> bool {
    hostname(address)
        .is_some_and(|(u, host)| u.scheme() == "https" && host.ends_with(".cdninstagram.com"))
}

/// Pages and frames come from Instagram only, also after a redirect; pictures, scripts and the rest from anywhere.
pub fn blocked_frame(resource_type: &str, url: &str) -> bool {
    matches!(resource_type, "mainFrame" | "subFrame") && !is_instagram_address(url)
}

/// Whether the sign-in window is done: a session is there, and it is new or the page has left Instagram's sign-in
/// and check pages. An old session that Instagram wants checked doesn't count.
pub fn signed_in_now(initial: Option<&str>, current: Option<&str>, url: &str) -> bool {
    let Some(current) = current.filter(|c| !c.is_empty()) else {
        return false;
    };
    if Some(current) != initial {
        return true;
    }
    Url::parse(url).is_ok_and(|u| !is_sign_in_path(u.path()))
}
