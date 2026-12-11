//! A stand-in for ffmpeg in tests. It takes TurboDL's join command line
//! (`-hide_banner -loglevel error -y -i <in>… <options> -f <format> <output>`) and writes the
//! output in the format `turbodl_testkit::fake_ffmpeg` reads: the format, the options and every
//! input's bytes with its `-map`s, in order.
//!
//! An input whose content starts with `FAKE:` steers it instead:
//! `FAKE:fail` (an ffmpeg-like error line, exit 1), `FAKE:silent-fail` (exit 1, no output),
//! `FAKE:no-mp4` (fails only for `-f mp4`, like a codec mp4 can't hold), `FAKE:sleep` (sleeps),
//! `FAKE:tree <file>` (starts a sleeping grandchild, writes "<own pid> <grandchild pid>" to
//! `<file>`, sleeps). `--fake-sleeper` alone makes it sleep (the grandchild).

use std::io::Write;
use std::process::{Command, Stdio, exit};
use std::thread::sleep;
use std::time::Duration;

/// Bounded so a test that fails to kill it does not leave it behind for long.
const LONG_SLEEP: Duration = Duration::from_secs(60);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--fake-sleeper") {
        sleep(LONG_SLEEP);
        return;
    }
    if args.len() < 4 || args[..4] != ["-hide_banner", "-loglevel", "error", "-y"] {
        eprintln!("fake-ffmpeg: unexpected command line {args:?}");
        exit(2);
    }
    let output = args.last().cloned().unwrap_or_default();
    let body = &args[4..args.len() - 1];
    let mut inputs: Vec<String> = Vec::new();
    let mut options: Vec<String> = Vec::new();
    let mut i = 0;
    while i < body.len() {
        if body[i] == "-i" && i + 1 < body.len() {
            inputs.push(body[i + 1].clone());
            i += 2;
        } else {
            options.push(body[i].clone());
            i += 1;
        }
    }
    let format = options
        .iter()
        .position(|a| a == "-f")
        .and_then(|i| options.get(i + 1))
        .cloned()
        .unwrap_or_default();

    let mut contents = Vec::new();
    for input in &inputs {
        let Ok(data) = std::fs::read(input) else {
            eprintln!("{input}: No such file or directory");
            exit(1);
        };
        if let Some(directive) = data.strip_prefix(b"FAKE:") {
            let directive = String::from_utf8_lossy(directive).trim().to_string();
            steer(&directive, input, &format);
        }
        contents.push(data);
    }

    let mut out = format!("FAKEMUX {format}\nOPTIONS {}\n", options.join(" ")).into_bytes();
    for (n, data) in contents.iter().enumerate() {
        let maps: Vec<String> = options
            .windows(2)
            .filter(|w| w[0] == "-map" && w[1].starts_with(&format!("{n}:")))
            .map(|w| w[1].clone())
            .collect();
        out.extend_from_slice(format!("INPUT {} {}\n", maps.join(","), data.len()).as_bytes());
        out.extend_from_slice(data);
    }
    let mut file = std::fs::File::create(&output).unwrap_or_else(|err| {
        eprintln!("{output}: {err}");
        exit(1);
    });
    file.write_all(&out).expect("write the output");
}

fn steer(directive: &str, input: &str, format: &str) {
    let (name, arg) = directive.split_once(' ').unwrap_or((directive, ""));
    match name {
        "fail" => {
            eprintln!(
                "[in#0 @ 0000] Error opening input: Invalid data found when processing input"
            );
            eprintln!("{input}: Invalid data found when processing input");
            exit(1);
        }
        "silent-fail" => exit(1),
        "no-mp4" if format == "mp4" => {
            eprintln!(
                "[mp4 @ 0000] Could not find tag for codec adpcm_ima_wav in stream #1, codec not currently supported in container"
            );
            exit(1);
        }
        "sleep" => {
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
            let tmp = format!("{arg}.tmp");
            std::fs::write(&tmp, format!("{} {}", std::process::id(), grandchild.id()))
                .expect("write pids");
            std::fs::rename(&tmp, arg).expect("publish pids");
            sleep(LONG_SLEEP);
            exit(0);
        }
        _ => {}
    }
}
