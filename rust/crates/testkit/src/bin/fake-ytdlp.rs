//! A stand-in for yt-dlp in tests (port of `apps/desktop/test/fixtures/fake-ytdlp.mjs`, plus
//! modes for timeouts and process trees). Behaviour is chosen by the path of the URL (the last
//! argument): `error`, `login`, `login-gated`, `garbage`, `args`, `sleep`, `tree`, `slow`,
//! `two-parts`, `empty` (exits without writing a file, like yt-dlp on a page with nothing to
//! download), anything else downloads normally. With `-J` it prints media info; pages on `127.0.0.1` describe
//! themselves: `GET <page>.info.json?f=<the -f selector>` on that server.
//!
//! Arguments before the real ones that start with `--fake-` control the fake (tests pass them
//! as the command's leading arguments): `--fake-pids=<file>` is where `tree` writes
//! "<own pid> <grandchild pid>"; `--fake-log=<file>` gets one line per run, its yt-dlp
//! arguments as a JSON array; `--fake-gate=<file>`: `login-gated` waits for that file to exist,
//! then answers like `login`. `--fake-sleeper` alone makes it sleep (the grandchild).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio, exit};
use std::thread::sleep;
use std::time::Duration;

/// Bounded so a test that fails to kill it does not leave it behind for long.
const LONG_SLEEP: Duration = Duration::from_secs(60);

fn main() {
    let all: Vec<String> = std::env::args().skip(1).collect();
    if all.first().map(String::as_str) == Some("--fake-sleeper") {
        sleep(LONG_SLEEP);
        return;
    }
    let pids_file = all
        .iter()
        .find_map(|a| a.strip_prefix("--fake-pids="))
        .map(str::to_string);
    let log_file = all
        .iter()
        .find_map(|a| a.strip_prefix("--fake-log="))
        .map(str::to_string);
    let gate_file = all
        .iter()
        .find_map(|a| a.strip_prefix("--fake-gate="))
        .map(str::to_string);
    let args: Vec<String> = all
        .into_iter()
        .filter(|a| !a.starts_with("--fake-"))
        .collect();
    if let Some(file) = &log_file {
        let line = format!(
            "[{}]\n",
            args.iter()
                .map(|a| json_string(a))
                .collect::<Vec<_>>()
                .join(",")
        );
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .expect("log the run");
    }
    let url = args.last().cloned().unwrap_or_default();
    let (host, path) = split_url(&url);
    let mode = path
        .trim_start_matches('/')
        .split('?')
        .next()
        .unwrap_or("")
        .to_string();
    let after = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let has = |flag: &str| args.iter().any(|a| a == flag);

    if std::env::var("PYTHONUTF8").as_deref() != Ok("1") {
        eprintln!("ERROR: PYTHONUTF8 not set");
        exit(3);
    }
    let cookie_file = after("--cookies");
    let cookie_header = args
        .windows(2)
        .any(|w| w[0] == "--add-headers" && w[1].to_ascii_lowercase().starts_with("cookie:"));
    if cookie_header {
        eprintln!("ERROR: a Cookie header reached yt-dlp");
        exit(4);
    }
    if mode == "login-gated" {
        let gate = gate_file.expect("login-gated needs --fake-gate");
        let started = std::time::Instant::now();
        while !Path::new(&gate).exists() && started.elapsed() < LONG_SLEEP {
            sleep(Duration::from_millis(10));
        }
    }
    match mode.as_str() {
        "error" => {
            eprintln!("WARNING: something");
            eprintln!("ERROR: [generic] Unsupported URL: {url}");
            exit(1);
        }
        "login" | "login-gated" => {
            let jar = cookie_file
                .as_deref()
                .and_then(|f| std::fs::read_to_string(f).ok())
                .unwrap_or_default();
            let signed_in = jar.starts_with("# Netscape HTTP Cookie File")
                && jar.split('\n').any(|l| l.ends_with("\tsession\tok"));
            if !signed_in {
                eprintln!(
                    "ERROR: [youtube] login: Sign in to confirm your age. This video may be inappropriate for some users. Use --cookies-from-browser or --cookies for the authentication."
                );
                exit(1);
            }
        }
        "sleep" => {
            eprintln!("WARNING: still working");
            sleep(LONG_SLEEP);
            exit(0);
        }
        "tree" => {
            let grandchild = Command::new(std::env::current_exe().expect("own path"))
                .arg("--fake-sleeper")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the grandchild");
            if let Some(file) = &pids_file {
                let tmp = format!("{file}.tmp");
                std::fs::write(&tmp, format!("{} {}", std::process::id(), grandchild.id()))
                    .expect("write pids");
                std::fs::rename(&tmp, file).expect("publish pids");
            }
            sleep(LONG_SLEEP);
            exit(0);
        }
        _ => {}
    }
    if has("-J") {
        match mode.as_str() {
            "garbage" => println!("this is not JSON"),
            "args" => {
                let env = |name: &str| std::env::var(name).unwrap_or_default();
                println!(
                    "{{\"args\":[{}],\"env\":{{\"PYTHONUTF8\":{},\"PYTHONIOENCODING\":{}}}}}",
                    args.iter()
                        .map(|a| json_string(a))
                        .collect::<Vec<_>>()
                        .join(","),
                    json_string(&env("PYTHONUTF8")),
                    json_string(&env("PYTHONIOENCODING")),
                );
            }
            _ if host == "127.0.0.1" => {
                let selector = after("-f").unwrap_or_default();
                let (status, body) = http_get(&format!(
                    "{url}.info.json?f={}",
                    encode_uri_component(&selector)
                ));
                if !(200..300).contains(&status) {
                    eprintln!("ERROR: [generic] info {status}");
                    exit(1);
                }
                print!("{body}");
            }
            _ => println!(
                "{{\"title\":\"Info\",\"formats\":[{{\"height\":720,\"vcodec\":\"avc1\"}}]}}"
            ),
        }
        exit(0);
    }
    download(
        &mode,
        &after("-o").unwrap_or_default(),
        cookie_file.as_deref(),
    );
}

/// Progress lines, then the file (1500 bytes) and its `TDLFILE` line.
fn download(mode: &str, template: &str, cookie_file: Option<&str>) {
    if mode == "empty" {
        return;
    }
    let file = template
        .replace("%(title).150B", "Vidéo Zoë")
        .replace("%(ext)s", "mp4");
    let parts = if mode == "two-parts" { 2 } else { 1 };
    let total = 1000u64;
    let steps: u64 = if mode == "slow" { 400 } else { 4 };
    let interval = Duration::from_millis(match mode {
        "slow" => 50,
        "two-parts" => 20,
        _ => 5,
    });
    let mut out = std::io::stdout();
    for _ in 0..parts {
        for step in 1..=steps {
            sleep(interval);
            let done = (total * step + steps / 2) / steps;
            let _ = writeln!(
                out,
                "TDLPROG {done} {total} NA {} {}",
                100 * step,
                steps - step
            );
            let _ = out.flush();
        }
    }
    let path = Path::new(&file);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("create the output folder");
    }
    std::fs::write(path, vec![0u8; 1500]).expect("write the output");
    if let (Some(cookie_file), Some(dir)) = (cookie_file, path.parent()) {
        std::fs::write(dir.join("cookie-file.txt"), cookie_file).expect("note the cookie file");
    }
    let _ = writeln!(out, "TDLFILE {file}");
}

/// (host, path with query) of an absolute URL.
fn split_url(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    (host.to_string(), path.to_string())
}

/// A plain HTTP/1.1 GET to a local server: (status, body).
fn http_get(url: &str) -> (u16, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let mut stream = TcpStream::connect(authority).expect("connect to the test server");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )
    .expect("send the request");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the response");
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

/// JavaScript's `encodeURIComponent`.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
