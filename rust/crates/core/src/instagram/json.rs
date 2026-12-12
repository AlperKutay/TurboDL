//! Searching Instagram's JSON for objects of a known shape, wherever its pages happen to nest them
//! (TS `json.ts`).
//!
//! Documents are read by a small parser of our own rather than serde_json, for two reasons:
//! - Instagram's ids (`pk`) are 64-bit and past what a double holds. The TS reader keeps such a number as its own
//!   digits (a `JSON.parse` reviver reading the number's source text); the parser here applies the same rule while
//!   it still has the text: a number that is not a safe integer and is written as `-?[0-9]+` becomes a string.
//!   serde_json can only do that with its `arbitrary_precision` feature, which would change number handling for
//!   every crate in the workspace.
//! - Objects keep their keys in the order written (a repeated key keeps its first place and its last value, as in
//!   JavaScript), whatever serde_json features other crates turn on. The search sorts keys itself, by UTF-16 code
//!   units as JavaScript's default sort does; tagged posts read a connection's keys in written order.
//!
//! What JavaScript would keep that a Rust string cannot: a lone surrogate escape (`"\ud83d"`) becomes U+FFFD.
//! Documents nested deeper than [`MAX_DEPTH`] do not parse (network data must not overflow the stack).

use indexmap::IndexMap;

/// A JSON value as JavaScript holds it: numbers are doubles (long ids already turned into strings).
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(JsonObject),
}

/// An object, its keys in the order the document wrote them.
pub type JsonObject = IndexMap<String, Json>;

/// Nesting deeper than this does not parse.
pub const MAX_DEPTH: usize = 256;

/// The largest integer a double holds exactly (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Plain JSON, or what Instagram sends instead: a `for (;;);` / `while(1);` guard in front, or several JSON values,
/// one per line (its route data). Several values come back as an array; `Null` when nothing parses.
pub fn parse_document(text: &str) -> Json {
    fn value(body: &str) -> Option<Json> {
        let mut rest = js_trim_start(body);
        for guard in ["for (;;);", "while(1);"] {
            if let Some(after) = rest.strip_prefix(guard) {
                rest = after;
            }
        }
        parse_json(rest)
    }
    if let Some(whole) = value(text) {
        return whole;
    }
    // split on /\r?\n/
    let lines: Vec<Json> = text
        .split('\n')
        .filter_map(|line| value(line.strip_suffix('\r').unwrap_or(line)))
        .collect();
    if lines.is_empty() {
        Json::Null
    } else {
        Json::Array(lines)
    }
}

/// Whether `text` has a value (outside strings) nested deeper than [`MAX_DEPTH`], the parser's limit: a document
/// [`parse_document`] gives up on for its depth rather than for not being JSON. Counted without parsing, so it needs
/// no stack.
pub fn nests_too_deep(text: &str) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        // a value inside `depth` brackets is at the parser's depth `depth` (the outermost at 0); a key goes with a
        // value at the same depth
        match byte {
            b'"' | b'{' | b'[' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n' if depth > MAX_DEPTH => {
                return true;
            }
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// Each document parsed with [`parse_document`], those that gave nothing (or `null`) left out.
pub fn parse_documents<S: AsRef<str>>(documents: &[S]) -> Vec<Json> {
    documents
        .iter()
        .map(|d| parse_document(d.as_ref()))
        .filter(|d| *d != Json::Null)
        .collect()
}

/// Every object `matches` accepts, depth-first: roots and arrays in order, an object before what it holds, an
/// object's keys sorted (by UTF-16 code units, as JavaScript sorts strings).
pub fn objects_in<'a, I>(
    roots: I,
    mut matches: impl FnMut(&JsonObject) -> bool,
) -> Vec<&'a JsonObject>
where
    I: IntoIterator<Item = &'a Json>,
{
    fn visit<'a>(
        value: &'a Json,
        matches: &mut dyn FnMut(&JsonObject) -> bool,
        found: &mut Vec<&'a JsonObject>,
    ) {
        match value {
            Json::Array(items) => {
                for item in items {
                    visit(item, matches, found);
                }
            }
            Json::Object(object) => {
                if matches(object) {
                    found.push(object);
                }
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                for key in keys {
                    visit(&object[key.as_str()], matches, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    for root in roots {
        visit(root, &mut matches, &mut found);
    }
    found
}

/// The same, in page documents (each parsed with [`parse_document`]); the objects found are copies.
pub fn objects_in_documents<S: AsRef<str>>(
    documents: &[S],
    matches: impl FnMut(&JsonObject) -> bool,
) -> Vec<JsonObject> {
    let roots = parse_documents(documents);
    objects_in(&roots, matches).into_iter().cloned().collect()
}

/// The value is an object (`isJson`).
pub fn is_json(v: Option<&Json>) -> bool {
    matches!(v, Some(Json::Object(_)))
}

/// The value is an array (`Array.isArray`).
pub fn is_array(v: Option<&Json>) -> bool {
    matches!(v, Some(Json::Array(_)))
}

/// A string, or a whole number as one, written as JavaScript's `String()` writes it (Instagram sends ids both ways).
pub fn str(v: Option<&Json>) -> Option<String> {
    match v? {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) if n.is_finite() && n.trunc() == *n => Some(js_number_string(*n)),
        _ => None,
    }
}

/// A finite number, or a string JavaScript's `Number()` reads as one.
pub fn num(v: Option<&Json>) -> Option<f64> {
    match v? {
        Json::Number(n) if n.is_finite() => Some(*n),
        Json::String(s) if !js_trim(s).is_empty() => {
            let n = js_string_to_number(s);
            n.is_finite().then_some(n)
        }
        _ => None,
    }
}

/// [`num`] without its fraction (`Math.trunc`).
pub fn int(v: Option<&Json>) -> Option<i64> {
    num(v).map(|n| n.trunc() as i64)
}

/// The object at `path` under `v`, if each step is one.
pub fn dict<'a>(v: Option<&'a Json>, path: &[&str]) -> Option<&'a JsonObject> {
    let mut current = v?;
    for key in path {
        current = match current {
            Json::Object(o) => o.get(*key)?,
            _ => return None,
        };
    }
    match current {
        Json::Object(o) => Some(o),
        _ => None,
    }
}

/// The object at `path` under the object `o`.
pub fn dict_of<'a>(o: &'a JsonObject, path: &[&str]) -> Option<&'a JsonObject> {
    match path.split_first() {
        None => Some(o),
        Some((first, rest)) => dict(o.get(*first), rest),
    }
}

/// The objects in an array (anything else in it left out).
pub fn arr(v: Option<&Json>) -> Vec<&JsonObject> {
    match v {
        Some(Json::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Json::Object(o) => Some(o),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// An http(s) address.
pub fn url(v: Option<&Json>) -> Option<String> {
    match v? {
        Json::String(s) => {
            let starts = |prefix: &str| {
                s.as_bytes()
                    .get(..prefix.len())
                    .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
            };
            (starts("http://") || starts("https://")).then(|| s.clone())
        }
        _ => None,
    }
}

/// JavaScript's whitespace (`String.prototype.trim`): Rust's set differs (it has U+0085, lacks U+FEFF).
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `String.prototype.trim`.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// `String.prototype.trimStart`.
pub(crate) fn js_trim_start(s: &str) -> &str {
    s.trim_start_matches(is_js_whitespace)
}

/// A number as JavaScript's `String()` writes it.
pub(crate) fn js_number_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    let size = n.abs();
    if (1e-6..1e21).contains(&size) {
        // Rust writes the shortest digits that read back, without an exponent, as JavaScript does in this range.
        return format!("{n}");
    }
    let text = format!("{n:e}");
    match text.split_once('e') {
        Some((digits, exponent)) if !exponent.starts_with('-') => format!("{digits}e+{exponent}"),
        _ => text,
    }
}

/// JavaScript's `Number(string)`: NaN for what it does not read.
fn js_string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let bytes = t.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'0' {
        let radix = match bytes[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            return radix_number(&t[2..], radix);
        }
    }
    let (sign, unsigned) = match bytes[0] {
        b'+' => (1.0, &t[1..]),
        b'-' => (-1.0, &t[1..]),
        _ => (1.0, t),
    };
    if unsigned == "Infinity" {
        return sign * f64::INFINITY;
    }
    if !is_decimal_literal(unsigned) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// Digits in `radix` (no sign, no separators), as a number; NaN when there are none or one doesn't belong.
fn radix_number(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut exact: Option<u128> = Some(0);
    let mut approx = 0.0_f64;
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else {
            return f64::NAN;
        };
        exact = exact
            .and_then(|v| v.checked_mul(radix as u128))
            .and_then(|v| v.checked_add(d as u128));
        approx = approx * radix as f64 + d as f64;
    }
    exact.map_or(approx, |v| v as f64)
}

/// `digits[.digits][e[+-]digits]`, `.digits…` or `digits.…`: what `Number()` reads after an optional sign.
fn is_decimal_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let whole = digits(&mut i);
    let mut fraction = 0;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        fraction = digits(&mut i);
    }
    if whole + fraction == 0 {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == bytes.len()
}

/// `JSON.parse` with the TS reviver that keeps long ids: None where it would throw.
fn parse_json(text: &str) -> Option<Json> {
    parse_with(text, true)
}

/// Plain `JSON.parse` (no reviver): every number a double; None where it throws.
pub(crate) fn parse_json_plain(text: &str) -> Option<Json> {
    parse_with(text, false)
}

fn parse_with(text: &str, long_ids: bool) -> Option<Json> {
    let mut parser = Parser {
        text,
        bytes: text.as_bytes(),
        at: 0,
        long_ids,
    };
    parser.skip_whitespace();
    let value = parser.value(0)?;
    parser.skip_whitespace();
    (parser.at == parser.bytes.len()).then_some(value)
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    /// Whether an integer past a double becomes its digits (the TS reviver) or a double.
    long_ids: bool,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// JSON's own whitespace: space, tab, LF, CR.
    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(Json::String),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Option<Json> {
        if self.text[self.at..].starts_with(word) {
            self.at += word.len();
            Some(value)
        } else {
            None
        }
    }

    fn object(&mut self, depth: usize) -> Option<Json> {
        self.at += 1;
        let mut object = JsonObject::new();
        self.skip_whitespace();
        if self.eat(b'}') {
            return Some(Json::Object(object));
        }
        loop {
            self.skip_whitespace();
            if self.peek()? != b'"' {
                return None;
            }
            let key = self.string()?;
            self.skip_whitespace();
            if !self.eat(b':') {
                return None;
            }
            self.skip_whitespace();
            let value = self.value(depth + 1)?;
            // a repeated key keeps its first place and takes the last value, as in JavaScript
            object.insert(key, value);
            self.skip_whitespace();
            if self.eat(b',') {
                continue;
            }
            return self.eat(b'}').then_some(Json::Object(object));
        }
    }

    fn array(&mut self, depth: usize) -> Option<Json> {
        self.at += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.eat(b']') {
            return Some(Json::Array(items));
        }
        loop {
            self.skip_whitespace();
            items.push(self.value(depth + 1)?);
            self.skip_whitespace();
            if self.eat(b',') {
                continue;
            }
            return self.eat(b']').then_some(Json::Array(items));
        }
    }

    fn string(&mut self) -> Option<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let start = self.at;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.at += 1;
            }
            // runs between ASCII stops are whole UTF-8 sequences
            out.push_str(&self.text[start..self.at]);
            match self.peek()? {
                b'"' => {
                    self.at += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.at += 1;
                    let escaped = self.peek()?;
                    self.at += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let unit = self.hex4()?;
                            out.push(self.code_point(unit));
                        }
                        _ => return None,
                    }
                }
                _ => return None, // a control character
            }
        }
    }

    /// The character a `\u` escape starts; a surrogate pair takes the following `\u` escape too.
    fn code_point(&mut self, unit: u16) -> char {
        if (0xd800..0xdc00).contains(&unit) && self.text[self.at..].starts_with("\\u") {
            let back = self.at;
            self.at += 2;
            match self.hex4() {
                Some(low) if (0xdc00..0xe000).contains(&low) => {
                    let c = 0x10000 + ((unit as u32 - 0xd800) << 10) + (low as u32 - 0xdc00);
                    return char::from_u32(c).unwrap_or('\u{fffd}');
                }
                _ => self.at = back,
            }
        }
        char::from_u32(unit as u32).unwrap_or('\u{fffd}')
    }

    fn hex4(&mut self) -> Option<u16> {
        let digits = self.text.get(self.at..self.at + 4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.at += 4;
        u16::from_str_radix(digits, 16).ok()
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.at;
        self.eat(b'-');
        match self.peek()? {
            b'0' => self.at += 1,
            b'1'..=b'9' => self.digits(),
            _ => return None,
        }
        let mut integer = true;
        if self.eat(b'.') {
            integer = false;
            if !self.peek()?.is_ascii_digit() {
                return None;
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            integer = false;
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.peek()?.is_ascii_digit() {
                return None;
            }
            self.digits();
        }
        let source = &self.text[start..self.at];
        let value: f64 = source.parse().ok()?;
        let safe = value.is_finite() && value.trunc() == value && value.abs() <= MAX_SAFE_INTEGER;
        if self.long_ids && integer && !safe {
            // an id past what a double holds keeps its digits
            return Some(Json::String(source.to_string()));
        }
        Some(Json::Number(value))
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
    }
}
