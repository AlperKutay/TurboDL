//! Doubles written as JavaScript's `JSON.stringify` writes them, for the API's clients: a whole number goes out as
//! `7`, where serde writes `7.0`. Fractions and numbers from 1e21 on keep serde_json's own text, which is JS's
//! (`7.5`, `1e-7`, `1e+21`).

use serde::Serializer;

/// Past this JS writes whole numbers with an exponent too.
const EXPONENT_FROM: f64 = 1e21;

/// For `#[serde(serialize_with = "...")]` on an `Option<f64>`.
pub fn option<S: Serializer>(value: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(n) => number(*n, s),
        None => s.serialize_none(),
    }
}

/// A whole finite number under 1e21 as JS writes it: the shortest digits that read back as it, then zeros, which is
/// what Rust's `Display` writes (`2^66` is `73786976294838210000`, not its exact value), and `-0` as `0`.
fn number<S: Serializer>(n: f64, s: S) -> Result<S::Ok, S::Error> {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < EXPONENT_FROM {
        let digits = n.to_string();
        if let Ok(whole) = digits.parse::<i128>() {
            return s.serialize_i128(whole);
        }
    }
    s.serialize_f64(n)
}
