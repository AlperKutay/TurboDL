//! `JSON.parse` and `JSON.stringify` as JavaScript does them, for the code that must hand a browser page the very
//! text the Electron app would have: objects keep their keys in the order written (integer-like keys first, as a
//! JavaScript object iterates them), numbers are doubles written as JavaScript writes them.

use serde_json::to_string as quote;

use super::json::{Json, JsonObject, js_number_string, parse_json_plain};

/// `JSON.parse(text)`; None where it throws.
pub fn parse(text: &str) -> Option<Json> {
    parse_json_plain(text)
}

/// `JSON.stringify(value)`.
pub fn stringify(value: &Json) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

/// An object from pairs, the first of a repeated key keeping its place and the last its value.
pub fn object<K: Into<String>>(pairs: impl IntoIterator<Item = (K, Json)>) -> Json {
    let mut map = JsonObject::new();
    for (k, v) in pairs {
        map.insert(k.into(), v);
    }
    Json::Object(map)
}

/// A string value.
pub fn string(text: &str) -> Json {
    Json::String(text.to_string())
}

fn write(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Number(n) if n.is_finite() => out.push_str(&js_number_string(*n)),
        Json::Number(_) => out.push_str("null"),
        Json::String(s) => out.push_str(&quote(s).expect("a string is JSON")),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        Json::Object(map) => {
            out.push('{');
            let mut first = true;
            for (key, value) in in_property_order(map) {
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(&quote(key).expect("a string is JSON"));
                out.push(':');
                write(value, out);
            }
            out.push('}');
        }
    }
}

/// A canonical array index (`0`, `7`, `4294967294`; not `01`, not `4294967295`).
fn array_index(key: &str) -> Option<u32> {
    if !key.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || key.len() > 10
        || (key.len() > 1 && key.starts_with('0'))
    {
        return None;
    }
    key.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

/// An object's keys as JavaScript lists them: array indices ascending, then the others as written.
fn in_property_order(map: &JsonObject) -> Vec<(&String, &Json)> {
    let mut indexed: Vec<(u32, &String, &Json)> = Vec::new();
    let mut named: Vec<(&String, &Json)> = Vec::new();
    for (key, value) in map {
        match array_index(key) {
            Some(index) => indexed.push((index, key, value)),
            None => named.push((key, value)),
        }
    }
    indexed.sort_by_key(|(index, _, _)| *index);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(named)
        .collect()
}
