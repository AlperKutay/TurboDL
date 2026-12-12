//! What an Instagram address points at (TS `links.ts`).

use serde::{Deserialize, Serialize};
use url::Url;

/// What an Instagram address points at. Post and story links under a username are posts and stories, not profiles.
/// A story link without `item` is the account's stories page (`/stories/<username>/`): all of its current stories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InstagramLink {
    Post {
        code: String,
    },
    Story {
        username: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
    },
    Highlight {
        id: String,
    },
    Profile {
        username: String,
    },
    Saved {
        username: String,
    },
}

/// Instagram's own first path parts, which are never usernames.
const RESERVED: [&str; 23] = [
    "p",
    "reel",
    "reels",
    "tv",
    "stories",
    "s",
    "explore",
    "accounts",
    "direct",
    "about",
    "legal",
    "developer",
    "web",
    "api",
    "challenge",
    "emails",
    "privacy",
    "terms",
    "ar",
    "music",
    "audio",
    "locations",
    "topics",
];
const POST_PARTS: [&str; 4] = ["p", "reel", "reels", "tv"];

/// `/^[a-z0-9._]{1,30}$/i` (ASCII letters only, as in JavaScript).
pub(crate) fn is_username(name: &str) -> bool {
    (1..=30).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
}

pub fn parse_instagram_link(address: &str) -> Option<InstagramLink> {
    let u = Url::parse(address).ok()?;
    let host = u.host_str()?.to_lowercase();
    if host != "instagram.com" && !host.ends_with(".instagram.com") {
        return None;
    }
    let parts: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    let first = parts.first().copied();
    if first == Some("s") && parts.len() > 1 {
        return shared_highlight(parts[1]);
    }
    if first == Some("stories") && parts.len() >= 3 {
        return Some(if parts[1] == "highlights" {
            InstagramLink::Highlight {
                id: parts[2].to_string(),
            }
        } else {
            InstagramLink::Story {
                username: parts[1].to_string(),
                item: Some(parts[2].to_string()),
            }
        });
    }
    if first == Some("stories") && parts.len() == 2 {
        let username = parts[1].to_lowercase();
        return (username != "highlights" && is_username(&username)).then_some(
            InstagramLink::Story {
                username,
                item: None,
            },
        );
    }
    if let Some(at) = parts.iter().position(|p| POST_PARTS.contains(p))
        && at + 1 < parts.len()
        && at <= 1
    {
        return Some(InstagramLink::Post {
            code: parts[at + 1].to_string(),
        });
    }
    let name = first?.to_lowercase();
    if RESERVED.contains(&name.as_str()) || !is_username(&name) {
        return None;
    }
    if parts.get(1) == Some(&"saved") {
        return Some(InstagramLink::Saved { username: name });
    }
    if parts.len() == 1 || (parts.len() == 2 && (parts[1] == "reels" || parts[1] == "tagged")) {
        return Some(InstagramLink::Profile { username: name });
    }
    None
}

/// The share sheet's `/s/<base64 of "highlight:<id>">`; the code may come URL-safe and without its padding.
fn shared_highlight(code: &str) -> Option<InstagramLink> {
    let mut text = code.replace('-', "+").replace('_', "/");
    text.push_str(&"=".repeat((4 - text.len() % 4) % 4));
    // atob gives each byte as one character (Latin-1)
    let decoded: String = atob(&text)?.into_iter().map(char::from).collect();
    let id = decoded.strip_prefix("highlight:")?;
    (!id.is_empty()).then(|| InstagramLink::Highlight { id: id.to_string() })
}

/// The browser's `atob` (forgiving base64): whitespace dropped, padding optional, spare bits ignored.
fn atob(text: &str) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = text
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .collect();
    if data.len().is_multiple_of(4) {
        if data.ends_with(b"==") {
            data.truncate(data.len() - 2);
        } else if data.ends_with(b"=") {
            data.truncate(data.len() - 1);
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for b in data {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}
