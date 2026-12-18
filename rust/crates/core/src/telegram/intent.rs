//! What a message from the bound chat means (TS `telegram/intent.ts`): a command, profile names, links, a .txt list,
//! or something the bot can't read.

use std::collections::HashSet;

use super::types::TgMessage;
use crate::instagram::json::is_js_whitespace;
use crate::instagram::links::{InstagramLink, parse_instagram_link};
use crate::instagram::options::profile_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Start,
    Help,
    Status,
    Stop,
    List,
}

impl Command {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "start" => Self::Start,
            "help" => Self::Help,
            "status" => Self::Status,
            "stop" => Self::Stop,
            "list" => Self::List,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Command {
        name: Command,
    },
    Profile {
        name: String,
    },
    /// Several names, each once, in the order sent; no cap here: the list's own check refuses too many.
    Names {
        names: Vec<String>,
    },
    /// Links to download, and how many saved-collection links were left out.
    Links {
        urls: Vec<String>,
        saved: usize,
    },
    /// A `.txt`.
    Document {
        file_id: String,
        file_name: String,
        size: Option<u64>,
    },
    OtherFile,
    Unknown,
}

/// `/^https?:\/\//i`.
fn is_link(token: &str) -> bool {
    let b = token.as_bytes();
    let starts = |prefix: &str| {
        b.get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix.as_bytes()))
    };
    starts("http://") || starts("https://")
}

/// `/\.txt$/i`.
fn is_txt(name: &str) -> bool {
    name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".txt")
}

/// What the owner meant: a command, profile names, links, a .txt list of either, or something it can't read.
pub fn read_intent(message: &TgMessage) -> Intent {
    if let Some(doc) = &message.document {
        let file_name = doc.file_name.clone().unwrap_or_default();
        if !is_txt(&file_name) {
            return Intent::OtherFile;
        }
        return Intent::Document {
            file_id: doc.file_id.clone(),
            file_name,
            size: doc.file_size,
        };
    }
    let Some(text) = &message.text else {
        return Intent::OtherFile;
    };
    // split on /[\s,]+/ with JavaScript's whitespace
    let tokens: Vec<&str> = text
        .split(|c: char| c == ',' || is_js_whitespace(c))
        .filter(|t| !t.is_empty())
        .collect();
    let Some(first) = tokens.first() else {
        return Intent::Unknown;
    };

    if let Some(command) = first.strip_prefix('/') {
        let name = command.split('@').next().unwrap_or_default().to_lowercase();
        return Command::parse(&name).map_or(Intent::Unknown, |name| Intent::Command { name });
    }

    if let Some(names) = tokens
        .iter()
        .map(|t| profile_name(t))
        .collect::<Option<Vec<_>>>()
    {
        // every name: the list's own check refuses too many, in the app's words
        let mut seen = HashSet::new();
        let mut unique: Vec<String> = names
            .into_iter()
            .filter(|n| seen.insert(n.clone()))
            .collect();
        return if unique.len() == 1 {
            Intent::Profile {
                name: unique.remove(0),
            }
        } else {
            Intent::Names { names: unique }
        };
    }

    if tokens.iter().all(|t| is_link(t)) {
        let mut urls = Vec::new();
        let mut saved = 0;
        for url in tokens {
            match parse_instagram_link(url) {
                Some(InstagramLink::Profile { .. }) => return Intent::Unknown,
                Some(InstagramLink::Saved { .. }) => saved += 1,
                _ => urls.push(url.to_string()),
            }
        }
        return Intent::Links { urls, saved };
    }
    Intent::Unknown
}
