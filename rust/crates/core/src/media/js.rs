//! JavaScript number semantics the TypeScript parsers rely on.

use std::sync::LazyLock;

use regex::Regex;
use url::Url;

/// `Number(text)`: NaN when the text is not a number. Empty text is 0.
pub(crate) fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        return 0.0;
    }
    let radix = |digits: &str, radix: u32| {
        u64::from_str_radix(digits, radix)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN)
    };
    let lower = t.to_ascii_lowercase();
    if let Some(d) = lower.strip_prefix("0x") {
        return radix(d, 16);
    }
    if let Some(d) = lower.strip_prefix("0o") {
        return radix(d, 8);
    }
    if let Some(d) = lower.strip_prefix("0b") {
        return radix(d, 2);
    }
    // Rust also accepts "inf", "nan" and "infinity"; JavaScript only spells "Infinity".
    if lower.bytes().any(|b| b.is_ascii_alphabetic() && b != b'e') {
        return match t.trim_start_matches(['+', '-']) {
            "Infinity" => t
                .replace("Infinity", "inf")
                .parse::<f64>()
                .unwrap_or(f64::NAN),
            _ => f64::NAN,
        };
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

static FLOAT_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[+-]?(?:[0-9]+\.?[0-9]*(?:[eE][+-]?[0-9]+)?|\.[0-9]+(?:[eE][+-]?[0-9]+)?)")
        .unwrap()
});

/// `parseFloat(text)`: the longest numeric prefix, NaN when there is none.
pub(crate) fn js_parse_float(text: &str) -> f64 {
    FLOAT_PREFIX
        .find(text.trim_start())
        .and_then(|m| m.as_str().parse::<f64>().ok())
        .unwrap_or(f64::NAN)
}

/// `Number(text) || 0`.
pub(crate) fn number_or_zero(text: &str) -> f64 {
    let n = js_number(text);
    if n.is_nan() { 0.0 } else { n }
}

/// `Number(text)` when it is finite.
pub(crate) fn finite_number(text: &str) -> Option<f64> {
    Some(js_number(text)).filter(|n| n.is_finite())
}

/// `String(number)` for the values the parsers print: integers without a fraction.
pub(crate) fn js_num_string(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i128)
    } else {
        format!("{value}")
    }
}

/// `new URL(reference, base).toString()`; the error is the offending text.
pub(crate) fn resolve_url(reference: &str, base: &str) -> Result<String, String> {
    let base = Url::parse(base).map_err(|_| format!("Invalid URL: {base}"))?;
    base.join(reference)
        .map(|u| u.to_string())
        .map_err(|_| format!("Invalid URL: {reference}"))
}
