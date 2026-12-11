//! Reading what the fake ffmpeg (`src/bin/fake-ffmpeg.rs`) wrote: it stands in for the TS tests'
//! `streamsOf`, which asked the real ffmpeg what a joined file holds.
//!
//! The file is `FAKEMUX <format>\n`, `OPTIONS <options>\n`, then per input
//! `INPUT <its -map values, comma-joined> <length>\n` followed by its bytes.

use std::path::Path;

/// One input of a join: its `-map` values and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinedInput {
    pub maps: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeJoin {
    /// The `-f` value: `mp4`, `matroska` or `mp3`.
    pub format: String,
    /// Every argument but the inputs and the output, space-joined.
    pub options: String,
    pub inputs: Vec<JoinedInput>,
}

/// Parses a file the fake ffmpeg wrote; `None` when it is something else.
pub fn read_join(path: &Path) -> Option<FakeJoin> {
    let bytes = std::fs::read(path).ok()?;
    let mut rest: &[u8] = &bytes;
    let mut line = || -> Option<String> {
        let end = rest.iter().position(|b| *b == b'\n')?;
        let text = String::from_utf8(rest[..end].to_vec()).ok()?;
        rest = &rest[end + 1..];
        Some(text)
    };
    let format = line()?.strip_prefix("FAKEMUX ")?.to_string();
    let options = line()?.strip_prefix("OPTIONS ")?.to_string();
    drop(line);
    let mut inputs = Vec::new();
    while !rest.is_empty() {
        let end = rest.iter().position(|b| *b == b'\n')?;
        let header = std::str::from_utf8(&rest[..end]).ok()?;
        let (maps, len) = header.strip_prefix("INPUT ")?.rsplit_once(' ')?;
        let len: usize = len.parse().ok()?;
        let data = rest.get(end + 1..end + 1 + len)?.to_vec();
        rest = &rest[end + 1 + len..];
        inputs.push(JoinedInput {
            maps: maps.to_string(),
            data,
        });
    }
    Some(FakeJoin {
        format,
        options,
        inputs,
    })
}
