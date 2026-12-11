//! Kept cookies into the browser and back (TS `electronCookie`/`fromElectronCookie` in `partition.ts`, over the
//! DevTools protocol's cookie format).

use chromiumoxide::cdp::browser_protocol::network::{
    Cookie, CookieParam, CookieSameSite, TimeSinceEpoch,
};
use turbodl_core::model::{BrowserCookie, SameSite};

use super::Site;

/// A kept cookie as the browser sets it: a host-only cookie by its address alone, any other by its domain too.
pub(crate) fn cookie_param(c: &BrowserCookie, site: &Site) -> CookieParam {
    let host = c.domain.trim_start_matches('.');
    let path = if c.path.is_empty() { "/" } else { &c.path };
    let mut param = CookieParam::new(c.name.clone(), c.value.clone());
    param.url = Some(format!("{}://{host}{path}", site.scheme_for(host)));
    if !c.host_only {
        param.domain = Some(c.domain.clone());
    }
    param.path = Some(path.to_string());
    param.secure = Some(c.secure);
    param.http_only = c.http_only;
    param.same_site = match c.same_site {
        Some(SameSite::Strict) => Some(CookieSameSite::Strict),
        Some(SameSite::Lax) => Some(CookieSameSite::Lax),
        Some(SameSite::NoRestriction) => Some(CookieSameSite::None),
        Some(SameSite::Unspecified) | None => None,
    };
    if c.expires > 0.0 {
        param.expires = Some(TimeSinceEpoch::new(c.expires));
    }
    param
}

/// A browser cookie as TurboDL keeps it. A host-only cookie's domain has no leading dot; a session cookie has no
/// expiry (0).
pub(crate) fn from_browser(c: &Cookie) -> BrowserCookie {
    BrowserCookie {
        domain: c.domain.clone(),
        host_only: !c.domain.starts_with('.'),
        path: c.path.clone(),
        secure: c.secure,
        expires: if c.session || c.expires <= 0.0 {
            0.0
        } else {
            c.expires.floor()
        },
        name: c.name.clone(),
        value: c.value.clone(),
        http_only: Some(c.http_only),
        same_site: Some(match c.same_site {
            Some(CookieSameSite::Strict) => SameSite::Strict,
            Some(CookieSameSite::Lax) => SameSite::Lax,
            Some(CookieSameSite::None) => SameSite::NoRestriction,
            None => SameSite::Unspecified,
        }),
    }
}

/// The value of a non-empty `sessionid` among `cookies`.
pub(crate) fn session_value(cookies: &[BrowserCookie]) -> Option<String> {
    cookies
        .iter()
        .find(|c| c.name == "sessionid" && !c.value.is_empty())
        .map(|c| c.value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(host_only: bool) -> BrowserCookie {
        BrowserCookie {
            domain: if host_only {
                "www.instagram.com".into()
            } else {
                ".instagram.com".into()
            },
            host_only,
            path: String::new(),
            secure: true,
            expires: 1_900_000_000.0,
            name: "sessionid".into(),
            value: "s1".into(),
            http_only: Some(true),
            same_site: Some(SameSite::NoRestriction),
        }
    }

    #[test]
    fn a_host_only_cookie_goes_in_by_its_address_alone() {
        let p = cookie_param(&kept(true), &Site::instagram());
        assert_eq!(p.url.as_deref(), Some("https://www.instagram.com/"));
        assert_eq!(p.domain, None);
        assert_eq!(p.path.as_deref(), Some("/"));
        assert_eq!(p.secure, Some(true));
        assert_eq!(p.http_only, Some(true));
        assert_eq!(p.same_site, Some(CookieSameSite::None));
        assert_eq!(p.expires.map(|e| *e.inner()), Some(1_900_000_000.0));
    }

    #[test]
    fn a_domain_cookie_keeps_its_domain_and_a_session_cookie_has_no_expiry() {
        let mut c = kept(false);
        c.expires = 0.0;
        c.same_site = Some(SameSite::Unspecified);
        c.http_only = None;
        let p = cookie_param(&c, &Site::instagram());
        assert_eq!(p.url.as_deref(), Some("https://instagram.com/"));
        assert_eq!(p.domain.as_deref(), Some(".instagram.com"));
        assert!(p.expires.is_none());
        assert!(p.same_site.is_none());
        assert!(p.http_only.is_none());
    }

    #[test]
    fn the_stand_in_site_gets_its_own_scheme() {
        let site = Site::with_test_site(Some("http://127.0.0.1:5000"));
        let mut c = kept(true);
        c.domain = "127.0.0.1".into();
        let p = cookie_param(&c, &site);
        assert_eq!(p.url.as_deref(), Some("http://127.0.0.1/"));
    }

    fn browser_cookie(domain: &str, session: bool, same_site: Option<CookieSameSite>) -> Cookie {
        let mut cookie = serde_json::json!({
            "name": "csrftoken", "value": "c", "domain": domain, "path": "/",
            "expires": if session { -1.0 } else { 1_900_000_000.7 }, "size": 10, "httpOnly": false, "secure": true,
            "session": session, "priority": "Medium", "sourceScheme": "Secure", "sourcePort": 443,
        });
        // the browser leaves `sameSite` out when the cookie has none
        if let Some(s) = same_site {
            cookie["sameSite"] = s.as_ref().into();
        }
        serde_json::from_value(cookie).expect("a cookie")
    }

    #[test]
    fn a_browser_cookie_comes_back_with_host_only_expiry_and_same_site() {
        let c = from_browser(&browser_cookie(
            ".instagram.com",
            false,
            Some(CookieSameSite::Lax),
        ));
        assert!(!c.host_only);
        assert_eq!(c.expires, 1_900_000_000.0);
        assert_eq!(c.same_site, Some(SameSite::Lax));
        assert_eq!(c.http_only, Some(false));
        let c = from_browser(&browser_cookie("www.instagram.com", true, None));
        assert!(c.host_only);
        assert_eq!(c.expires, 0.0);
        assert_eq!(c.same_site, Some(SameSite::Unspecified));
        let c = from_browser(&browser_cookie(
            "www.instagram.com",
            false,
            Some(CookieSameSite::None),
        ));
        assert_eq!(c.same_site, Some(SameSite::NoRestriction));
    }

    #[test]
    fn the_session_is_a_non_empty_sessionid() {
        let mut empty = kept(true);
        empty.value.clear();
        assert_eq!(session_value(std::slice::from_ref(&empty)), None);
        assert_eq!(session_value(&[empty, kept(false)]).as_deref(), Some("s1"));
    }
}
