//! The crash log: a panic in a release Windows build has no console, so its message and location
//! are appended to `<data dir>/crash.log`. What else must be readable without a console (a
//! takeover of the Electron app's data that failed, a browser or command registration that failed) goes there too
//! ([`report`]).

use std::io::Write;
use std::path::Path;

pub const FILE_NAME: &str = "crash.log";

/// One log entry: a time stamp, the location and the message, then a blank line.
pub fn format_entry(time: &str, location: &str, message: &str) -> String {
    format!(
        "[{time}] panic at {location}
{message}

"
    )
}

/// Appends an entry to `<data_dir>/crash.log`; best effort, so a failure is returned for the
/// caller to ignore.
pub fn append(data_dir: &Path, location: &str, message: &str) -> std::io::Result<()> {
    write_entry(data_dir, &format_entry(&now(), location, message))
}

/// Appends `message` with a time stamp to `<data_dir>/crash.log`; best effort, as [`append`].
pub fn append_line(data_dir: &Path, message: &str) -> std::io::Result<()> {
    write_entry(data_dir, &format!("[{}] {message}\n\n", now()))
}

/// A failure on stderr and in the crash log (the installed Windows app has no console); best effort.
pub fn report(data_dir: &Path, message: &str) {
    eprintln!("{message}");
    let _ = append_line(data_dir, message);
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn write_entry(data_dir: &Path, entry: &str) -> std::io::Result<()> {
    let _ = std::fs::create_dir_all(data_dir);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join(FILE_NAME))?;
    file.write_all(entry.as_bytes())
}

/// The panic's message, whichever type it carries.
pub fn message_of(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_hold_the_time_location_and_message() {
        assert_eq!(
            format_entry("2026-12-10 09:00:00", "src/a.rs:3:5", "boom"),
            "[2026-12-10 09:00:00] panic at src/a.rs:3:5
boom

"
        );
    }

    #[test]
    fn append_creates_the_folder_and_keeps_earlier_entries() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("not").join("yet");
        append(&data, "a.rs:1:1", "first").unwrap();
        append(&data, "b.rs:2:2", "second").unwrap();
        let log = std::fs::read_to_string(data.join(FILE_NAME)).unwrap();
        assert!(log.contains(
            "panic at a.rs:1:1
first
"
        ));
        assert!(log.contains(
            "panic at b.rs:2:2
second
"
        ));
        assert!(log.find("first").unwrap() < log.find("second").unwrap());
    }

    #[test]
    fn a_reported_failure_is_kept_in_the_log() {
        let root = tempfile::tempdir().unwrap();
        report(root.path(), "Could not write the turbodl command: denied");
        let log = std::fs::read_to_string(root.path().join(FILE_NAME)).unwrap();
        assert!(log.ends_with("] Could not write the turbodl command: denied\n\n"));
    }

    #[test]
    fn append_fails_quietly_when_the_folder_is_a_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(append(&file, "a.rs:1:1", "boom").is_err());
    }
}
