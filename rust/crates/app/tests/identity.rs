//! The switch from the Electron app left nothing of the preview behind: no preview name, folder or identity, and no
//! "until cutover" gate, in any crate's sources (and the app's `build.rs`, which names the exe). Lives in `tests/` so
//! it never finds its own patterns.

use std::path::{Path, PathBuf};

/// Matched ignoring case.
const LEFTOVERS: [&str; 9] = [
    "turbodl-rust",
    "rustpreview",
    "rust preview",
    "rust-preview",
    "preview_note",
    "until cutover",
    "before cutover",
    "until the switch",
    "after the switch",
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_preview_leftovers_in_the_sources() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = vec![crates.join("app").join("build.rs")];
    for entry in std::fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 100, "found only {} files", files.len());
    let mut found = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap().to_lowercase();
        for (n, line) in text.lines().enumerate() {
            for leftover in LEFTOVERS {
                if line.contains(leftover) {
                    found.push(format!("{}:{}: {leftover}", file.display(), n + 1));
                }
            }
        }
    }
    assert!(found.is_empty(), "preview leftovers:\n{}", found.join("\n"));
}
