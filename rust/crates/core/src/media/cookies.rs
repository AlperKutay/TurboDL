//! Browser cookies for yt-dlp (TS `media/cookies.ts`).

use std::future::Future;
use std::io;
use std::path::PathBuf;

use url::Url;

use crate::model::BrowserCookie;

fn breaks_line(text: &str) -> bool {
    text.contains(['\t', '\r', '\n'])
}

/// Netscape cookies.txt for yt-dlp (`--cookies`). Python's loader insists that the "include
/// subdomains" flag matches a leading dot on the domain, so both come from `host_only`.
pub fn netscape_cookies(cookies: &[BrowserCookie]) -> String {
    let mut lines = vec!["# Netscape HTTP Cookie File".to_string()];
    for c in cookies {
        let host = c.domain.trim_start_matches('.');
        let path = if c.path.is_empty() { "/" } else { &c.path };
        if host.is_empty()
            || c.name.is_empty()
            || breaks_line(&format!("{host}{path}{}{}", c.name, c.value))
        {
            continue;
        }
        let expires = if c.expires.is_finite() && c.expires > 0.0 {
            c.expires.floor() as u64
        } else {
            0
        };
        let domain = if c.host_only {
            host.to_string()
        } else {
            format!(".{host}")
        };
        lines.push(
            [
                domain.as_str(),
                if c.host_only { "FALSE" } else { "TRUE" },
                path,
                if c.secure { "TRUE" } else { "FALSE" },
                &expires.to_string(),
                &c.name,
                &c.value,
            ]
            .join("\t"),
        );
    }
    format!("{}\n", lines.join("\n"))
}

/// A Cookie request header as session cookies for the URL's host only.
pub fn cookies_from_header(header: Option<&str>, url: &str) -> Vec<BrowserCookie> {
    let Some(header) = header.filter(|h| !h.is_empty()) else {
        return Vec::new();
    };
    let Ok(u) = Url::parse(url) else {
        return Vec::new();
    };
    let host = u.host_str().unwrap_or("");
    let mut out = Vec::new();
    for part in header.split(';') {
        let eq = part.find('=');
        let name = match eq {
            Some(eq) if eq > 0 => part[..eq].trim(),
            _ => "",
        };
        if name.is_empty() {
            continue;
        }
        out.push(BrowserCookie {
            domain: host.to_string(),
            host_only: true,
            path: "/".into(),
            secure: u.scheme() == "https",
            expires: 0.0,
            name: name.to_string(),
            value: part[eq.unwrap_or(0) + 1..].trim().to_string(),
            http_only: None,
            same_site: None,
        });
    }
    out
}

fn write_private(path: &std::path::Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

/// Runs `f` with a private temporary cookie file (`None` when there are no cookies) and deletes it
/// afterwards, also when `f` fails, panics or is dropped. The error is a failure to create the
/// file; whatever `f` returns (including its own errors) is passed through.
pub async fn with_cookie_file<T, F, Fut>(cookies: Option<&[BrowserCookie]>, f: F) -> io::Result<T>
where
    F: FnOnce(Option<PathBuf>) -> Fut,
    Fut: Future<Output = T>,
{
    let Some(cookies) = cookies.filter(|c| !c.is_empty()) else {
        return Ok(f(None).await);
    };
    // The directory (owner-only on Unix) and the file in it vanish when `dir` is dropped.
    let dir = tempfile::Builder::new().prefix("turbodl-ck-").tempdir()?;
    let file = dir.path().join("cookies.txt");
    write_private(&file, &netscape_cookies(cookies))?;
    let result = f(Some(file)).await;
    drop(dir);
    Ok(result)
}
