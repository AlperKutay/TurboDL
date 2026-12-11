//! Cookie files for yt-dlp (TS `test/media/cookies.test.ts`).

use std::path::PathBuf;

use turbodl_core::media::cookies::{cookies_from_header, netscape_cookies, with_cookie_file};
use turbodl_core::model::BrowserCookie;

fn cookie(
    domain: &str,
    host_only: bool,
    secure: bool,
    expires: f64,
    name: &str,
    value: &str,
) -> BrowserCookie {
    BrowserCookie {
        domain: domain.into(),
        host_only,
        path: "/".into(),
        secure,
        expires,
        name: name.into(),
        value: value.into(),
        http_only: None,
        same_site: None,
    }
}

fn domain_cookie() -> BrowserCookie {
    cookie(
        ".youtube.com",
        false,
        true,
        1999999999.75,
        "SAPISID",
        "a/b=c",
    )
}

fn host_cookie() -> BrowserCookie {
    cookie(
        "www.youtube.com",
        true,
        false,
        0.0,
        "PREF",
        "f6=\"40000000\"",
    )
}

#[test]
fn writes_one_tab_separated_line_per_cookie_under_the_netscape_header() {
    let text = netscape_cookies(&[domain_cookie(), host_cookie()]);
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(
        lines,
        [
            "# Netscape HTTP Cookie File",
            ".youtube.com\tTRUE\t/\tTRUE\t1999999999\tSAPISID\ta/b=c",
            "www.youtube.com\tFALSE\t/\tFALSE\t0\tPREF\tf6=\"40000000\"",
            "",
        ]
    );
}

#[test]
fn keeps_the_subdomain_flag_in_step_with_the_leading_dot() {
    let text = netscape_cookies(&[
        BrowserCookie {
            domain: "youtube.com".into(),
            ..domain_cookie()
        },
        BrowserCookie {
            domain: ".www.youtube.com".into(),
            ..host_cookie()
        },
    ]);
    let lines: Vec<&str> = text.split('\n').collect();
    assert!(lines[1].starts_with(".youtube.com\tTRUE\t"));
    assert!(lines[2].starts_with("www.youtube.com\tFALSE\t"));
}

#[test]
fn drops_cookies_that_would_break_the_file() {
    let text = netscape_cookies(&[
        BrowserCookie {
            value: "a\tb".into(),
            ..host_cookie()
        },
        BrowserCookie {
            name: "".into(),
            ..host_cookie()
        },
        BrowserCookie {
            name: "x\ny".into(),
            ..host_cookie()
        },
        BrowserCookie {
            domain: ".".into(),
            ..host_cookie()
        },
    ]);
    assert_eq!(text, "# Netscape HTTP Cookie File\n");
}

#[test]
fn an_empty_path_becomes_the_root_and_a_bad_expiry_a_session_cookie() {
    let text = netscape_cookies(&[BrowserCookie {
        path: "".into(),
        expires: f64::NAN,
        ..host_cookie()
    }]);
    assert_eq!(
        text.split('\n').nth(1).unwrap(),
        "www.youtube.com\tFALSE\t/\tFALSE\t0\tPREF\tf6=\"40000000\""
    );
}

#[test]
fn turns_a_cookie_header_into_session_cookies_for_that_host_only() {
    assert_eq!(
        cookies_from_header(
            Some("a=1; b=x=y ;bad; =z"),
            "https://cdn.example.com/v/master.m3u8"
        ),
        [
            cookie("cdn.example.com", true, true, 0.0, "a", "1"),
            cookie("cdn.example.com", true, true, 0.0, "b", "x=y"),
        ]
    );
    assert_eq!(cookies_from_header(None, "https://x.example/"), []);
    assert_eq!(cookies_from_header(Some("a=1"), "not a url"), []);
}

#[test]
fn http_urls_give_insecure_cookies() {
    let cookies = cookies_from_header(Some("a=1"), "http://x.example/");
    assert!(!cookies[0].secure);
}

#[tokio::test]
async fn hands_over_a_private_cookie_file_and_deletes_it_afterwards() {
    let mut seen = PathBuf::new();
    let result = with_cookie_file(Some(&[host_cookie()]), |file| {
        seen = file.clone().unwrap();
        async move {
            let file = file.unwrap();
            assert!(std::fs::read_to_string(&file).unwrap().contains("\tPREF\t"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&file).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            7
        }
    })
    .await
    .unwrap();
    assert_eq!(result, 7);
    let dir = seen.parent().unwrap();
    assert!(
        dir.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("turbodl-ck-")
    );
    assert!(!dir.exists());
}

#[tokio::test]
async fn deletes_the_file_even_when_the_work_fails() {
    let mut seen = PathBuf::new();
    let result: Result<(), &str> = with_cookie_file(Some(&[host_cookie()]), |file| {
        seen = file.unwrap();
        async { Err("boom") }
    })
    .await
    .unwrap();
    assert_eq!(result, Err("boom"));
    assert!(!seen.exists());
}

#[tokio::test]
async fn deletes_the_file_when_the_work_panics() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(PathBuf::new()));
    let seen_in = seen.clone();
    let task = tokio::spawn(async move {
        let _ = with_cookie_file(Some(&[host_cookie()]), |file| {
            *seen_in.lock().unwrap() = file.unwrap();
            async { panic!("boom") }
        })
        .await;
    });
    assert!(task.await.unwrap_err().is_panic());
    assert!(!seen.lock().unwrap().exists());
}

#[tokio::test]
async fn passes_none_when_there_are_no_cookies() {
    assert_eq!(
        with_cookie_file(Some(&[]), |file| async move { file })
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        with_cookie_file(None, |file| async move { file })
            .await
            .unwrap(),
        None
    );
}
